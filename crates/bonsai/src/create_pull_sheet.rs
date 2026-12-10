//! The New Pull Request sheet (CONTEXT.md: Pull request): pick the base,
//! write a title and description, and create it on the provider. A branch
//! with commits the remote lacks is pushed first, with its upstream set.
//! Reviewers, assignees, labels and a milestone chosen here are set right
//! after it opens, each where the provider supports it.

use std::{sync::Arc, time::Duration};

use bonsai_git::{Head, PushRequest, Snapshot};
use bonsai_keychain::Secret;
use bonsai_providers::{
    AttachTo, HttpClient, ItemEdit, ItemKind, Label, Milestone, NewPullRequest, Person, Provider,
    PullRequest,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, ExternalPaths, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled, Subscription, Task, WeakEntity,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::{Accounts, account_provider},
    attach::{self, AttachSession, Finished},
    hosted::{Candidates, Milestones, RepoLabels, Target, due_text, label_color},
    repository::{RepositoryEvent, RepositoryModel},
    templates::{self, Template},
    ui::{
        button::{Button, ButtonSize, ButtonVariant, style_button},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        menu::{Menu, MenuItem, MenuState},
        tag::Tag,
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
    },
};

pub enum CreatePullEvent {
    Dismissed,
    /// Created; the list shows it.
    /// The pull request is open: as the host answered. Sent again once
    /// what didn't apply at first has been set again.
    Created(Box<PullRequest>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Form,
    Pushing,
    Creating,
    Done(Box<PullRequest>),
}

/// One thing New Pull Request sets once the pull request exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extra {
    Reviewers,
    Assignees,
    Labels,
    Milestone,
}

impl Extra {
    /// How it reads in "Couldn't set …".
    #[must_use]
    pub fn noun(self) -> &'static str {
        match self {
            Self::Reviewers => "the reviewers",
            Self::Assignees => "the assignees",
            Self::Labels => "the labels",
            Self::Milestone => "the milestone",
        }
    }
}

/// What to set on a new pull request once it is opened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Extras {
    /// Usernames asked to review.
    pub reviewers: Vec<String>,
    /// Usernames it is assigned to.
    pub assignees: Vec<String>,
    /// Label names.
    pub labels: Vec<String>,
    pub milestone: Option<Milestone>,
}

impl Extras {
    /// The parts with something chosen, in the order they are set.
    #[must_use]
    pub fn parts(&self) -> Vec<Extra> {
        [
            (Extra::Reviewers, !self.reviewers.is_empty()),
            (Extra::Assignees, !self.assignees.is_empty()),
            (Extra::Labels, !self.labels.is_empty()),
            (Extra::Milestone, self.milestone.is_some()),
        ]
        .into_iter()
        .filter_map(|(part, chosen)| chosen.then_some(part))
        .collect()
    }

    /// Just `parts` of these, the rest left empty.
    #[must_use]
    pub fn only(&self, parts: &[Extra]) -> Self {
        let has = |part| parts.contains(&part);
        Self {
            reviewers: if has(Extra::Reviewers) {
                self.reviewers.clone()
            } else {
                Vec::new()
            },
            assignees: if has(Extra::Assignees) {
                self.assignees.clone()
            } else {
                Vec::new()
            },
            labels: if has(Extra::Labels) {
                self.labels.clone()
            } else {
                Vec::new()
            },
            milestone: self.milestone.clone().filter(|_| has(Extra::Milestone)),
        }
    }
}

/// Which of the extras a provider can set from Bonsai: Bitbucket asks
/// for reviewers only; Azure DevOps sets none of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Pickers {
    pub reviewers: bool,
    pub assignees: bool,
    pub labels: bool,
    pub milestone: bool,
}

impl Pickers {
    #[must_use]
    pub fn of(provider: &dyn Provider) -> Self {
        Self {
            reviewers: provider.can_request_reviewers(),
            assignees: provider.can_assign(),
            labels: provider.capabilities().labels,
            milestone: provider.can_set_milestone(),
        }
    }

    #[must_use]
    pub fn any(self) -> bool {
        self.reviewers || self.assignees || self.labels || self.milestone
    }
}

/// Sets `extras` on pull request `number`, each part on its own so one
/// failing doesn't stop the rest, and says which parts failed and why.
pub async fn apply_extras(
    provider: &dyn Provider,
    api: &str,
    full_name: &str,
    number: u64,
    extras: &Extras,
) -> Vec<(Extra, String)> {
    let mut failed = Vec::new();
    for part in extras.parts() {
        let result = match part {
            Extra::Reviewers => {
                let reviewers: Vec<bonsai_providers::Reviewer> = extras
                    .reviewers
                    .iter()
                    .cloned()
                    .map(bonsai_providers::Reviewer::Person)
                    .collect();
                provider
                    .request_reviewers(api, full_name, number, &reviewers)
                    .await
            }
            Extra::Assignees => {
                provider
                    .set_assignees(
                        api,
                        full_name,
                        ItemKind::PullRequest,
                        number,
                        &extras.assignees,
                    )
                    .await
            }
            Extra::Labels => {
                let edit = ItemEdit {
                    labels: Some(extras.labels.clone()),
                    ..ItemEdit::default()
                };
                provider
                    .edit_item(api, full_name, ItemKind::PullRequest, number, &edit)
                    .await
            }
            Extra::Milestone => {
                let id = extras.milestone.as_ref().map(|m| m.id);
                provider
                    .set_milestone(api, full_name, ItemKind::PullRequest, number, id)
                    .await
            }
        };
        if let Err(error) = result {
            failed.push((part, error.to_string()));
        }
    }
    failed
}

/// Who can be asked to review a new pull request from `me`: code owners
/// of its changed files first (any the candidate list leaves out too),
/// then everyone else, never `me`.
#[must_use]
pub fn reviewer_choices(candidates: &[Person], owners: &[String], me: &str) -> Vec<Person> {
    let mut choices: Vec<Person> = owners
        .iter()
        .filter(|owner| !owner.eq_ignore_ascii_case(me))
        .map(|owner| {
            candidates
                .iter()
                .find(|p| p.username.eq_ignore_ascii_case(owner))
                .cloned()
                .unwrap_or_else(|| Person {
                    username: owner.clone(),
                    ..Person::default()
                })
        })
        .collect();
    for person in candidates {
        if !person.username.eq_ignore_ascii_case(me)
            && !choices
                .iter()
                .any(|c| c.username.eq_ignore_ascii_case(&person.username))
        {
            choices.push(person.clone());
        }
    }
    choices
}

/// Who a new pull request can be assigned to: `me` first, then the rest.
#[must_use]
pub fn assignee_choices(candidates: &[Person], me: &str) -> Vec<Person> {
    let mine = candidates
        .iter()
        .find(|p| p.username.eq_ignore_ascii_case(me))
        .cloned()
        .unwrap_or_else(|| Person {
            username: me.to_owned(),
            ..Person::default()
        });
    std::iter::once(mine)
        .chain(
            candidates
                .iter()
                .filter(|p| !p.username.eq_ignore_ascii_case(me))
                .cloned(),
        )
        .collect()
}

/// Adds `name` to `list`, or takes it off when it is there.
fn toggle(list: &mut Vec<String>, name: &str) {
    if let Some(i) = list.iter().position(|n| n.eq_ignore_ascii_case(name)) {
        list.remove(i);
    } else {
        list.push(name.to_owned());
    }
}

/// A title from a branch name: `feature/sync-bar` reads "Sync bar".
#[must_use]
pub fn title_from_branch(branch: &str) -> String {
    let last = branch.rsplit('/').next().unwrap_or(branch);
    let words = last.replace(['-', '_'], " ");
    let mut chars = words.trim().chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The branch a pull request most likely merges into: the remote's `main`,
/// `master`, `develop` or `trunk`, in that order.
#[must_use]
pub fn default_base(snapshot: &Snapshot, remote: &str, head: &str) -> String {
    ["main", "master", "develop", "trunk"]
        .into_iter()
        .find(|name| {
            *name != head
                && snapshot
                    .remote_branches
                    .iter()
                    .any(|b| b.remote == remote && b.name == *name)
        })
        .unwrap_or("main")
        .to_owned()
}

/// The branch a stacked `head` merges into: the one just below it in
/// `stack` (lowest first), by its name on `remote`, when it is there.
#[must_use]
pub fn stacked_base(
    snapshot: &Snapshot,
    remote: &str,
    head: &str,
    stack: &[String],
) -> Option<String> {
    let index = stack.iter().position(|name| name == head)?;
    let below = stack.get(index.checked_sub(1)?)?;
    let on_remote = crate::sync_bar::upstream_request(snapshot, below)
        .filter(|request| request.remote == remote)
        .map(|request| request.remote_branch.unwrap_or(request.branch));
    on_remote.or_else(|| {
        snapshot
            .remote_branches
            .iter()
            .any(|b| b.remote == remote && &b.name == below)
            .then(|| below.clone())
    })
}

/// The remote `head` is pushed to and, when it is the account's fork, the
/// fork's `owner/name`: a remote on the same host owned by the account
/// (the one `head` tracks first, then one named like the repository), or
/// else the repository's own remote.
#[must_use]
pub fn head_remote(snapshot: &Snapshot, target: &Target, head: &str) -> (String, Option<String>) {
    let me = &target.connected.account.username;
    let name = target
        .full_name
        .rsplit_once('/')
        .map_or(target.full_name.as_str(), |(_, name)| name);
    let forks: Vec<(&str, String)> = snapshot
        .remotes
        .iter()
        .filter_map(|remote| {
            // Where the branch goes when pushed, which a push URL can
            // point at a fork while fetches come from the repository.
            let (host, full_name) = remote
                .push_destination()
                .and_then(bonsai_providers::hosted_repository)?;
            let (owner, _) = full_name.split_once('/')?;
            (host.eq_ignore_ascii_case(&target.host)
                && owner.eq_ignore_ascii_case(me)
                && !full_name.eq_ignore_ascii_case(&target.full_name))
            .then_some((remote.name.as_str(), full_name))
        })
        .collect();
    let branch = snapshot.branches.iter().find(|b| b.name == head);
    let pushes_to = branch
        .and_then(|b| b.push.as_ref())
        .map(|p| p.remote.as_str());
    let tracked = branch
        .and_then(|b| b.upstream.as_ref())
        .map(|upstream| upstream.name.as_str());
    // Where the branch pushes first, then where it tracks, then a fork
    // named like the repository.
    let fork = forks
        .iter()
        .find(|(remote, _)| pushes_to == Some(*remote))
        .or_else(|| {
            forks
                .iter()
                .find(|(remote, _)| tracked.is_some_and(|t| t.starts_with(&format!("{remote}/"))))
        })
        .or_else(|| {
            forks.iter().find(|(_, full_name)| {
                full_name
                    .rsplit_once('/')
                    .is_some_and(|(_, n)| n.eq_ignore_ascii_case(name))
            })
        });
    match fork {
        Some((remote, full_name)) => ((*remote).to_owned(), Some(full_name.clone())),
        None => (target.remote.clone(), None),
    }
}

/// Whether `head` has commits the remote lacks: it has no upstream on
/// `remote`, or is ahead of it.
#[must_use]
pub fn needs_push(snapshot: &Snapshot, remote: &str, head: &str) -> bool {
    let branch = snapshot.branches.iter().find(|b| b.name == head);
    // A branch that pushes to `remote` instead of its upstream's.
    if let Some(push) = branch.and_then(|b| b.push.as_ref())
        && push.remote == remote
    {
        return push.tracking.as_ref().is_none_or(|t| t.ahead > 0);
    }
    let tracked = branch.and_then(|b| b.upstream.as_ref());
    match tracked {
        Some(upstream) => {
            upstream.gone || upstream.ahead > 0 || !upstream.name.starts_with(&format!("{remote}/"))
        }
        None => true,
    }
}

pub struct CreatePullSheet {
    model: Entity<RepositoryModel>,
    target: Target,
    token: Option<Secret>,
    client: Arc<dyn HttpClient>,
    head: Option<String>,
    base: Entity<InputState>,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    /// The repository's pull request templates, and the one in use.
    templates: Vec<Template>,
    template: Option<usize>,
    template_menu: Entity<MenuState>,
    /// The branch below this one in its stack, which the base starts as.
    stacked_on: Option<String>,
    draft: bool,
    phase: Phase,
    error: Option<SharedString>,
    /// The push queued before creating, by its operation name.
    push: Option<SharedString>,
    /// Whether the pull request is created once the push succeeds: not
    /// for a branch pushed as the sheet opens.
    create_after_push: bool,
    /// Which extras this provider can set, what is chosen, and what can be
    /// chosen from.
    pickers: Pickers,
    extras: Extras,
    candidates: Option<Candidates>,
    repo_labels: Option<RepoLabels>,
    milestones: Option<Milestones>,
    /// Who `CODEOWNERS` names for the files the branch changes.
    code_owners: Vec<String>,
    owners_task: Option<Task<()>>,
    reviewers_menu: Entity<MenuState>,
    assignees_menu: Entity<MenuState>,
    labels_menu: Entity<MenuState>,
    milestone_menu: Entity<MenuState>,
    /// The extras that didn't apply once the pull request opened, and why.
    unapplied: Vec<(Extra, SharedString)>,
    /// Setting the extras on the open pull request.
    applying: bool,
    /// Files being attached to the description.
    uploading: usize,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CreatePullEvent> for CreatePullSheet {}

impl CreatePullSheet {
    /// For the current branch, or for `start`'s branch (titled with its
    /// title) when given, such as one made from a commit in History.
    pub fn new(
        model: Entity<RepositoryModel>,
        target: Target,
        accounts: &Accounts,
        client: Arc<dyn HttpClient>,
        start: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = model.read(cx).snapshot().cloned();
        let (start, start_title) = start.unzip();
        let head = start.or_else(|| match snapshot.as_ref().map(|s| &s.head) {
            Some(Head::Branch { name, oid: Some(_) }) => Some(name.clone()),
            _ => None,
        });
        let base_name = match (&snapshot, &head) {
            (Some(snapshot), Some(head)) => default_base(snapshot, &target.remote, head),
            _ => "main".to_owned(),
        };
        let base = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Base branch");
            input.set_value(base_name, window, cx);
            input
        });
        let title = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Title");
            input.set_value(
                start_title
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| head.as_deref().map_or_default(title_from_branch)),
                window,
                cx,
            );
            input
        });
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(6)
                .placeholder("Description (Markdown)")
        });
        let mut subscriptions: Vec<Subscription> = [&base, &title]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        // A new base changes which files the branch changes, so who owns them.
        subscriptions.push(cx.subscribe(&base, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.find_owners(true, cx);
            }
        }));
        subscriptions.push(
            cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
                if let RepositoryEvent::OperationFinished { name, error, .. } = event
                    && this.push.as_ref() == Some(name)
                {
                    this.push = None;
                    match error {
                        None if this.create_after_push => this.create(cx),
                        None => {
                            this.phase = Phase::Form;
                            cx.notify();
                        }
                        Some(error) => {
                            this.error = Some(error.clone());
                            this.phase = Phase::Form;
                            cx.notify();
                        }
                    }
                }
            }),
        );
        let token = accounts
            .token(&target.connected)
            .or_else(|| crate::http::replaying().then(|| Secret::new("")));
        let found = templates::pull_templates(model.read(cx).repository().root());
        let pickers = Pickers::of(&*account_provider(
            &target.connected.account,
            client.clone(),
        ));
        let menu =
            |cx: &mut Context<Self>| cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(280.)));
        let mut this = Self {
            model,
            target,
            token,
            client,
            head,
            base,
            title,
            body,
            templates: Vec::new(),
            template: None,
            template_menu: cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(300.))),
            stacked_on: None,
            draft: false,
            phase: Phase::Form,
            error: None,
            push: None,
            create_after_push: true,
            pickers,
            extras: Extras::default(),
            candidates: None,
            repo_labels: None,
            milestones: None,
            code_owners: Vec::new(),
            owners_task: None,
            reviewers_menu: menu(cx),
            assignees_menu: menu(cx),
            labels_menu: menu(cx),
            milestone_menu: menu(cx),
            unapplied: Vec::new(),
            applying: false,
            uploading: 0,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.load_choices(cx);
        this.find_owners(false, cx);
        this.update_menus(cx);
        this.set_templates(found, window, cx);
        // Without a template, the branch's description starts the body.
        if this.templates.is_empty()
            && let (Some(snapshot), Some(head)) = (&snapshot, &this.head)
            && let Some(description) = snapshot.descriptions.get(head)
        {
            this.body.update(cx, |input, cx| {
                input.set_value(description.clone(), window, cx);
            });
        }
        this.find_stack(window, cx);
        this
    }

    /// When the branch is stacked on another, starts the base as that one,
    /// unless the base was already changed by hand.
    fn find_stack(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snapshot) = self.model.read(cx).snapshot().cloned() else {
            return;
        };
        let Some(head) = self.head.clone() else {
            return;
        };
        let Some(onto) = crate::sync_bar::main_base(&snapshot, &head) else {
            return;
        };
        let untouched = Self::value(&self.base, cx);
        let remote = self.target.remote.clone();
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn({
            let head = head.clone();
            async move { repository.branch_stack(&head, &onto) }
        });
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let Ok(stack) = task.await else {
                return;
            };
            let Some(below) = stacked_base(&snapshot, &remote, &head, &stack) else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if Self::value(&this.base, cx) != untouched {
                    return;
                }
                this.base
                    .update(cx, |input, cx| input.set_value(below.clone(), window, cx));
                this.stacked_on = Some(below);
                this.find_owners(false, cx);
                cx.notify();
            });
        }));
    }

    /// The provider and the account's API token, when it has one.
    fn session(&self) -> Option<(String, Box<dyn Provider>)> {
        let token = self.token.as_ref()?;
        let connected = &self.target.connected;
        Some((
            connected.api_token(token),
            account_provider(&connected.account, self.client.clone()),
        ))
    }

    /// Reads who can review and be assigned, the labels and the
    /// milestones, for the pickers the provider offers.
    fn load_choices(&mut self, cx: &mut Context<Self>) {
        let Some((api, provider)) = self.session() else {
            return;
        };
        let pickers = self.pickers;
        if !pickers.any() {
            return;
        }
        let full_name = self.target.full_name.clone();
        if pickers.reviewers || pickers.assignees {
            self.candidates = Some(Candidates::Loading);
        }
        if pickers.labels {
            self.repo_labels = Some(RepoLabels::Loading);
        }
        if pickers.milestone {
            self.milestones = Some(Milestones::Loading);
        }
        self.tasks.push(cx.spawn(async move |this, cx| {
            if pickers.reviewers || pickers.assignees {
                let result = provider.reviewer_candidates(&api, &full_name).await;
                let _ = this.update(cx, |this, cx| {
                    this.candidates = Some(match result {
                        Ok(people) => Candidates::Loaded(people),
                        Err(error) => Candidates::Failed(error.to_string().into()),
                    });
                    this.update_menus(cx);
                });
            }
            if pickers.labels {
                let result = provider.repo_labels(&api, &full_name).await;
                let _ = this.update(cx, |this, cx| {
                    this.repo_labels = Some(match result {
                        Ok(labels) => RepoLabels::Loaded(labels),
                        Err(error) => RepoLabels::Failed(error.to_string().into()),
                    });
                    this.update_menus(cx);
                });
            }
            if pickers.milestone {
                let result = provider.milestones(&api, &full_name).await;
                let _ = this.update(cx, |this, cx| {
                    this.milestones = Some(match result {
                        Ok(milestones) => Milestones::Loaded(milestones),
                        Err(error) => Milestones::Failed(error.to_string().into()),
                    });
                    this.update_menus(cx);
                });
            }
        }));
    }

    /// Reads who `CODEOWNERS` names for the files the branch changes
    /// against the base on the remote, off the main thread; `settle` waits
    /// for typing in the base to stop first.
    fn find_owners(&mut self, settle: bool, cx: &mut Context<Self>) {
        if !self.pickers.reviewers {
            return;
        }
        let Some(head) = self.head.clone() else {
            return;
        };
        let base = format!("{}/{}", self.target.remote, Self::value(&self.base, cx));
        let me = self.target.connected.account.username.clone();
        let repository = self.model.read(cx).repository().clone();
        let executor = cx.background_executor().clone();
        self.owners_task = Some(cx.spawn(async move |this, cx| {
            if settle {
                executor.timer(Duration::from_millis(300)).await;
            }
            let owners = cx
                .background_spawn(async move {
                    let Some(rules) = repository.code_owners() else {
                        return Vec::new();
                    };
                    let paths = repository.changed_paths(&base, &head).unwrap_or_default();
                    rules.people(paths.iter().map(String::as_str), &me)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.code_owners != owners {
                    this.code_owners = owners;
                    this.update_menus(cx);
                }
            });
        }));
    }

    /// The code owners of the changed files, by username.
    #[must_use]
    pub fn code_owners(&self) -> &[String] {
        &self.code_owners
    }

    /// The Reviewers menu.
    #[must_use]
    pub fn reviewers_menu(&self) -> &Entity<MenuState> {
        &self.reviewers_menu
    }

    #[must_use]
    pub fn pickers(&self) -> Pickers {
        self.pickers
    }

    #[must_use]
    pub fn extras(&self) -> &Extras {
        &self.extras
    }

    /// The extras that didn't apply once the pull request opened, and why.
    #[must_use]
    pub fn unapplied(&self) -> &[(Extra, SharedString)] {
        &self.unapplied
    }

    fn me(&self) -> &str {
        &self.target.connected.account.username
    }

    fn people(&self) -> &[Person] {
        match &self.candidates {
            Some(Candidates::Loaded(people)) => people,
            _ => &[],
        }
    }

    /// Asks `username` to review once it opens, or stops asking.
    pub fn toggle_reviewer(&mut self, username: &str, cx: &mut Context<Self>) {
        toggle(&mut self.extras.reviewers, username);
        self.update_menus(cx);
    }

    /// Assigns it to `username` once it opens, or stops.
    pub fn toggle_assignee(&mut self, username: &str, cx: &mut Context<Self>) {
        toggle(&mut self.extras.assignees, username);
        self.update_menus(cx);
    }

    /// Adds the label named `name` once it opens, or stops.
    pub fn toggle_label(&mut self, name: &str, cx: &mut Context<Self>) {
        toggle(&mut self.extras.labels, name);
        self.update_menus(cx);
    }

    /// Puts it in `milestone` once it opens; choosing the chosen one, or
    /// `None`, leaves it out of any.
    pub fn set_milestone(&mut self, milestone: Option<Milestone>, cx: &mut Context<Self>) {
        let current = self.extras.milestone.as_ref().map(|m| m.id);
        self.extras.milestone = milestone.filter(|m| Some(m.id) != current);
        self.update_menus(cx);
    }

    /// Opens `menu` again after a pick closed it, so several reviewers,
    /// assignees or labels are picked in one go.
    fn keep_open(menu: &Entity<MenuState>, window: &mut Window, cx: &mut Context<Self>) {
        menu.update(cx, |menu, cx| menu.open(window, cx));
    }

    /// Rebuilds the four menus from what can be chosen and what is.
    fn update_menus(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let reviewers = self.reviewer_items(&this);
        let assignees = self.assignee_items(&this);
        let labels = self.label_items(&this);
        let milestones = self.milestone_items(&this);
        for (menu, items) in [
            (&self.reviewers_menu, reviewers),
            (&self.assignees_menu, assignees),
            (&self.labels_menu, labels),
            (&self.milestone_menu, milestones),
        ] {
            menu.update(cx, |menu, cx| menu.set_items(items, cx));
        }
        cx.notify();
    }

    /// "Loading…" or why the list couldn't load, when there is nothing
    /// to choose.
    fn empty_note(
        id: &'static str,
        loading: bool,
        failed: Option<&SharedString>,
        what: &str,
        empty: &'static str,
    ) -> MenuItem {
        let note: SharedString = if loading {
            "Loading…".into()
        } else if let Some(error) = failed {
            format!("Couldn't load {what}: {error}").into()
        } else {
            empty.into()
        };
        MenuItem::label(id, note)
    }

    fn reviewer_items(&self, this: &WeakEntity<Self>) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::label(
            "create-pull.reviewers.heading",
            "Request Review",
        )];
        let mut choices = reviewer_choices(self.people(), &self.code_owners, self.me());
        // Anyone chosen stays listed, so they can be taken off.
        for name in &self.extras.reviewers {
            if !choices
                .iter()
                .any(|p| p.username.eq_ignore_ascii_case(name))
            {
                choices.push(Person {
                    username: name.clone(),
                    ..Person::default()
                });
            }
        }
        if choices.is_empty() {
            let failed = match &self.candidates {
                Some(Candidates::Failed(error)) => Some(error),
                _ => None,
            };
            items.push(Self::empty_note(
                "create-pull.reviewers.none",
                matches!(self.candidates, Some(Candidates::Loading)),
                failed,
                "who can review",
                "No one else can review this.",
            ));
        }
        for (index, person) in choices.into_iter().enumerate() {
            let owner = self
                .code_owners
                .iter()
                .any(|o| o.eq_ignore_ascii_case(&person.username));
            let chosen = self
                .extras
                .reviewers
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&person.username));
            let mut entry =
                MenuItem::new(("create-pull.reviewer", index), person.name().to_owned())
                    .checked(chosen);
            match (owner, person.display_name.is_some()) {
                (true, true) => {
                    entry = entry.description(format!("{} · Code owner", person.username));
                }
                (true, false) => entry = entry.description("Code owner"),
                (false, true) => entry = entry.description(person.username.clone()),
                (false, false) => {}
            }
            let this = this.clone();
            let username = person.username;
            items.push(entry.on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.toggle_reviewer(&username, cx);
                    Self::keep_open(&this.reviewers_menu, window, cx);
                });
            }));
        }
        items
    }

    fn assignee_items(&self, this: &WeakEntity<Self>) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::label(
            "create-pull.assignees.heading",
            "Assignees",
        )];
        let mut choices = assignee_choices(self.people(), self.me());
        for name in &self.extras.assignees {
            if !choices
                .iter()
                .any(|p| p.username.eq_ignore_ascii_case(name))
            {
                choices.push(Person {
                    username: name.clone(),
                    ..Person::default()
                });
            }
        }
        let me = self.me().to_owned();
        for (index, person) in choices.into_iter().enumerate() {
            let chosen = self
                .extras
                .assignees
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&person.username));
            let mine = person.username.eq_ignore_ascii_case(&me);
            let mut entry =
                MenuItem::new(("create-pull.assignee", index), person.name().to_owned())
                    .checked(chosen);
            match (mine, person.display_name.is_some()) {
                (true, true) => entry = entry.description(format!("{} · You", person.username)),
                (true, false) => entry = entry.description("You"),
                (false, true) => entry = entry.description(person.username.clone()),
                (false, false) => {}
            }
            let this = this.clone();
            let username = person.username;
            items.push(entry.on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.toggle_assignee(&username, cx);
                    Self::keep_open(&this.assignees_menu, window, cx);
                });
            }));
        }
        match &self.candidates {
            Some(Candidates::Loading) => items.push(MenuItem::label(
                "create-pull.assignees.loading",
                "Loading others…",
            )),
            Some(Candidates::Failed(error)) => items.push(MenuItem::label(
                "create-pull.assignees.failed",
                format!("Couldn't load who can be assigned: {error}"),
            )),
            _ => {}
        }
        items
    }

    /// The repository's labels, then any chosen that it doesn't list.
    fn label_choices(&self) -> Vec<Label> {
        let mut choices = match &self.repo_labels {
            Some(RepoLabels::Loaded(labels)) => labels.clone(),
            _ => Vec::new(),
        };
        for name in &self.extras.labels {
            if !choices.iter().any(|l| &l.name == name) {
                choices.push(Label {
                    name: name.clone(),
                    color: None,
                });
            }
        }
        choices
    }

    fn label_items(&self, this: &WeakEntity<Self>) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::label("create-pull.labels.heading", "Labels")];
        let choices = self.label_choices();
        if choices.is_empty() {
            let failed = match &self.repo_labels {
                Some(RepoLabels::Failed(error)) => Some(error),
                _ => None,
            };
            items.push(Self::empty_note(
                "create-pull.labels.none",
                matches!(self.repo_labels, Some(RepoLabels::Loading)),
                failed,
                "labels",
                "This repository has no labels.",
            ));
        }
        for (index, label) in choices.into_iter().enumerate() {
            let chosen = self.extras.labels.contains(&label.name);
            let mut entry =
                MenuItem::new(("create-pull.label", index), label.name.clone()).checked(chosen);
            if let Some(color) = label_color(&label) {
                entry = entry.leading(move |_, _| {
                    div()
                        .size(px(10.))
                        .rounded(px(999.))
                        .bg(color)
                        .into_any_element()
                });
            }
            let this = this.clone();
            let name = label.name;
            items.push(entry.on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.toggle_label(&name, cx);
                    Self::keep_open(&this.labels_menu, window, cx);
                });
            }));
        }
        items
    }

    fn milestone_items(&self, this: &WeakEntity<Self>) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::label(
            "create-pull.milestone.heading",
            "Milestone",
        )];
        let mut choices = match &self.milestones {
            Some(Milestones::Loaded(milestones)) => milestones.clone(),
            _ => Vec::new(),
        };
        let current = self.extras.milestone.clone();
        if let Some(current) = &current
            && !choices.iter().any(|m| m.id == current.id)
        {
            choices.insert(0, current.clone());
        }
        if choices.is_empty() {
            let failed = match &self.milestones {
                Some(Milestones::Failed(error)) => Some(error),
                _ => None,
            };
            items.push(Self::empty_note(
                "create-pull.milestone.none",
                matches!(self.milestones, Some(Milestones::Loading)),
                failed,
                "milestones",
                "This repository has no open milestones.",
            ));
        }
        let current = current.map(|m| m.id);
        for (index, milestone) in choices.into_iter().enumerate() {
            let mut entry =
                MenuItem::new(("create-pull.milestone", index), milestone.title.clone())
                    .checked(current == Some(milestone.id));
            if let Some(due) = &milestone.due_on {
                entry = entry.description(due_text(due));
            }
            let this = this.clone();
            items.push(entry.on_click(move |_, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.set_milestone(Some(milestone.clone()), cx);
                });
            }));
        }
        if current.is_some() {
            let this = this.clone();
            items.push(MenuItem::separator());
            items.push(
                MenuItem::new("create-pull.milestone.clear", "No Milestone").on_click(
                    move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.set_milestone(None, cx));
                    },
                ),
            );
        }
        items
    }

    #[must_use]
    pub fn stacked_on(&self) -> Option<&str> {
        self.stacked_on.as_deref()
    }

    /// Offers `templates`, starting from the first.
    pub fn set_templates(
        &mut self,
        templates: Vec<Template>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.templates = templates;
        templates::fill_menu(
            &self.template_menu,
            "create-pull.template",
            &self.templates,
            cx.entity().downgrade(),
            Self::use_template,
            cx,
        );
        if !self.templates.is_empty() {
            self.use_template(0, window, cx);
        }
    }

    /// Starts the description from a template.
    pub fn use_template(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(template) = self.templates.get(index).cloned() else {
            return;
        };
        self.template = Some(index);
        self.body
            .update(cx, |input, cx| input.set_value(template.body, window, cx));
        cx.notify();
    }

    #[must_use]
    pub fn body(&self, cx: &gpui_kit::App) -> String {
        self.body.read(cx).value().to_string()
    }

    #[must_use]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    #[must_use]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub fn set_draft(&mut self, draft: bool, cx: &mut Context<Self>) {
        self.draft = draft;
        cx.notify();
    }

    fn value(input: &Entity<InputState>, cx: &gpui_kit::App) -> String {
        input.read(cx).value().trim().to_owned()
    }

    /// The title's box.
    #[must_use]
    pub fn title_input(&self) -> &Entity<InputState> {
        &self.title
    }

    #[must_use]
    pub fn can_submit(&self, cx: &gpui_kit::App) -> bool {
        let base = Self::value(&self.base, cx);
        self.phase == Phase::Form
            && self.uploading == 0
            && self.head.as_deref().is_some_and(|head| head != base)
            && !base.is_empty()
            && !Self::value(&self.title, cx).is_empty()
    }

    /// Whether files can be attached to the description: on hosts that
    /// take them before the pull request exists.
    #[must_use]
    pub fn can_attach(&self) -> bool {
        account_provider(&self.target.connected.account, self.client.clone())
            .can_upload_attachments(AttachTo::New(ItemKind::PullRequest))
    }

    /// The files being attached.
    #[must_use]
    pub fn uploading(&self) -> usize {
        self.uploading
    }

    #[must_use]
    pub fn description(&self) -> &Entity<TextareaState> {
        &self.body
    }

    /// Asks for files to attach to the description.
    pub fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = attach::pick(cx, window, Self::attach_files);
        self.tasks.push(task);
    }

    /// Uploads files for the description, each at the caret.
    pub fn attach_files(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_attach() {
            attach::discard(&paths);
            return;
        }
        let Some(token) = self.token.clone() else {
            attach::discard(&paths);
            self.error = Some("This account has no token. Sign in again in Accounts.".into());
            cx.notify();
            return;
        };
        let connected = &self.target.connected;
        let session = AttachSession {
            provider: account_provider(&connected.account, self.client.clone()),
            api: connected.api_token(&token),
            full_name: self.target.full_name.clone(),
            to: AttachTo::New(ItemKind::PullRequest),
        };
        let body = self.body.clone();
        let (tasks, error) = attach::upload(&body, session, paths, window, cx, Self::attached);
        self.uploading += tasks.len();
        self.tasks.extend(tasks);
        self.error = error.map(Into::into);
        cx.notify();
    }

    fn attached(&mut self, finished: Finished, window: &mut Window, cx: &mut Context<Self>) {
        self.uploading = self.uploading.saturating_sub(1);
        let with = match &finished.result {
            Ok(markdown) => markdown.as_str(),
            Err(error) => {
                self.error = Some(error.clone().into());
                ""
            }
        };
        let body = self.body.clone();
        attach::finish_in(&body, &finished.placeholder, with, window, cx);
        cx.notify();
    }

    /// ⌘Enter in the sheet's boxes opens the pull request, as its button
    /// does when it can be pressed; it never reaches the app's Commit.
    fn on_send_key(&mut self, _: &crate::commands::Commit, _: &mut Window, cx: &mut Context<Self>) {
        if self.can_submit(cx) {
            self.submit(cx);
        }
    }

    /// Pushes the branch when the remote lacks commits, then creates the
    /// pull request.
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let Some(head) = self.head.clone() else {
            return;
        };
        if self.token.is_none() {
            self.error = Some("This account has no token. Sign in again in Accounts.".into());
            cx.notify();
            return;
        }
        self.error = None;
        let remote = self.head_remote(cx).0;
        let push = self
            .model
            .read(cx)
            .snapshot()
            .is_some_and(|s| needs_push(s, &remote, &head));
        if !push {
            self.create(cx);
            return;
        }
        self.queue_push(remote, head, true, cx);
    }

    /// Pushes the branch now, with its upstream set, without creating the
    /// pull request: for a branch made to open one from. The form waits
    /// until the push is done.
    pub fn push_now(&mut self, cx: &mut Context<Self>) {
        let Some(head) = self.head.clone() else {
            return;
        };
        let remote = self.head_remote(cx).0;
        self.queue_push(remote, head, false, cx);
    }

    fn queue_push(&mut self, remote: String, head: String, create: bool, cx: &mut Context<Self>) {
        let name: SharedString = format!("Push {head}").into();
        self.push = Some(name.clone());
        self.create_after_push = create;
        self.phase = Phase::Pushing;
        // A branch that pulls from its upstream and pushes here (a fork)
        // keeps that upstream.
        let keep_upstream = self.model.read(cx).snapshot().is_some_and(|s| {
            s.branches
                .iter()
                .any(|b| b.name == head && b.push.as_ref().is_some_and(|p| p.remote == remote))
        });
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    let request = PushRequest::new(remote, head);
                    let request = if keep_upstream {
                        request
                    } else {
                        request.set_upstream()
                    };
                    let pushing = crate::ci_notify::pushing(repository, &request);
                    repository.push(&request, Some(progress), Some(cancel))?;
                    crate::ci_notify::record_push(pushing);
                    Ok(())
                },
                cx,
            );
        });
        cx.notify();
    }

    /// Where the branch goes: see [`head_remote`].
    fn head_remote(&self, cx: &gpui_kit::App) -> (String, Option<String>) {
        match (self.model.read(cx).snapshot(), &self.head) {
            (Some(snapshot), Some(head)) => head_remote(snapshot, &self.target, head),
            _ => (self.target.remote.clone(), None),
        }
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let (Some(head), Some(token)) = (self.head.clone(), self.token.clone()) else {
            return;
        };
        let head_repo = self.head_remote(cx).1;
        let new = NewPullRequest {
            title: Self::value(&self.title, cx),
            body: self.body.read(cx).value().trim().to_owned(),
            head,
            head_repo,
            base: Self::value(&self.base, cx),
            draft: self.draft,
        };
        let connected = &self.target.connected;
        let provider = account_provider(&connected.account, self.client.clone());
        let api = connected.api_token(&token);
        let full_name = self.target.full_name.clone();
        // Only what this provider can set, in case the pickers were
        // filled some other way.
        let pickers = self.pickers;
        let extras = Extras {
            reviewers: if pickers.reviewers {
                self.extras.reviewers.clone()
            } else {
                Vec::new()
            },
            assignees: if pickers.assignees {
                self.extras.assignees.clone()
            } else {
                Vec::new()
            },
            labels: if pickers.labels {
                self.extras.labels.clone()
            } else {
                Vec::new()
            },
            milestone: self.extras.milestone.clone().filter(|_| pickers.milestone),
        };
        self.phase = Phase::Creating;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.create_pull_request(&api, &full_name, &new).await;
            let pull = match result {
                Ok(pull) => pull,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.error = Some(error.to_string().into());
                        this.phase = Phase::Form;
                        cx.notify();
                    });
                    return;
                }
            };
            // It's open; what doesn't apply is said, not undone.
            let failed = apply_extras(&*provider, &api, &full_name, pull.number, &extras).await;
            let _ = this.update(cx, |this, cx| {
                this.unapplied = failed
                    .into_iter()
                    .map(|(part, error)| (part, error.into()))
                    .collect();
                let pull = Box::new(pull);
                cx.emit(CreatePullEvent::Created(pull.clone()));
                this.phase = Phase::Done(pull);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Sets the extras that didn't apply again.
    pub fn retry_extras(&mut self, cx: &mut Context<Self>) {
        let Phase::Done(pull) = &self.phase else {
            return;
        };
        if self.applying || self.unapplied.is_empty() {
            return;
        }
        let Some((api, provider)) = self.session() else {
            return;
        };
        let number = pull.number;
        let created = pull.clone();
        let parts: Vec<Extra> = self.unapplied.iter().map(|(part, _)| *part).collect();
        let extras = self.extras.only(&parts);
        let full_name = self.target.full_name.clone();
        self.applying = true;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let failed = apply_extras(&*provider, &api, &full_name, number, &extras).await;
            let _ = this.update(cx, |this, cx| {
                this.applying = false;
                this.unapplied = failed
                    .into_iter()
                    .map(|(part, error)| (part, error.into()))
                    .collect();
                cx.emit(CreatePullEvent::Created(created));
                cx.notify();
            });
        }));
    }

    /// The row of Reviewers, Assignees, Labels and Milestone menus, and
    /// what is chosen in each as chips.
    fn render_pickers(&self, busy: bool, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let pickers = self.pickers;
        if !pickers.any() {
            return None;
        }
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let trigger = |menu: &Entity<MenuState>, name: &'static str, icon: LucideIcon| {
            let style = theme.clone();
            Menu::new(menu, name)
                .disabled(busy)
                .trigger_style_with(move |button| {
                    style_button(button, busy, ButtonVariant::Outline, ButtonSize::Sm, &style)
                })
                .trigger(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .text_xs()
                        .child(lucide(icon).size(px(13.)).text_color(c.muted_foreground))
                        .child(name)
                        .child(
                            lucide(LucideIcon::ChevronDown)
                                .size(px(12.))
                                .text_color(c.muted_foreground),
                        ),
                )
        };
        let extras = &self.extras;
        let mut buttons = div().flex().flex_wrap().items_center().gap(px(6.));
        if pickers.reviewers {
            buttons = buttons.child(trigger(
                &self.reviewers_menu,
                "Reviewers",
                LucideIcon::UserPlus,
            ));
        }
        if pickers.assignees {
            buttons = buttons.child(trigger(
                &self.assignees_menu,
                "Assignees",
                LucideIcon::UserCheck,
            ));
        }
        if pickers.labels {
            buttons = buttons.child(trigger(&self.labels_menu, "Labels", LucideIcon::Tag));
        }
        if pickers.milestone {
            buttons = buttons.child(trigger(
                &self.milestone_menu,
                "Milestone",
                LucideIcon::Milestone,
            ));
        }
        let this = cx.entity().downgrade();
        let mut chips = div().flex().flex_wrap().items_center().gap(px(6.));
        let mut any = false;
        for (i, name) in extras.reviewers.iter().enumerate() {
            any = true;
            let owner = self
                .code_owners
                .iter()
                .any(|o| o.eq_ignore_ascii_case(name));
            let text = if owner {
                format!("{name} · Code owner")
            } else {
                name.clone()
            };
            let (this, name) = (this.clone(), name.clone());
            chips = chips.child(
                Tag::new(("create-pull.reviewer-chip", i), text)
                    .icon(if owner {
                        LucideIcon::ShieldCheck
                    } else {
                        LucideIcon::Eye
                    })
                    .when(!busy, |tag| {
                        tag.on_remove(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.toggle_reviewer(&name, cx));
                        })
                    }),
            );
        }
        for (i, name) in extras.assignees.iter().enumerate() {
            any = true;
            let (this, name) = (this.clone(), name.clone());
            chips = chips.child(
                Tag::new(("create-pull.assignee-chip", i), name.clone())
                    .icon(LucideIcon::UserCheck)
                    .when(!busy, |tag| {
                        tag.on_remove(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.toggle_assignee(&name, cx));
                        })
                    }),
            );
        }
        let labels = self.label_choices();
        for (i, name) in extras.labels.iter().enumerate() {
            any = true;
            let color = labels
                .iter()
                .find(|l| &l.name == name)
                .and_then(label_color);
            let (this, name) = (this.clone(), name.clone());
            chips = chips.child(
                Tag::new(("create-pull.label-chip", i), name.clone())
                    .map(|tag| match color {
                        Some(color) => tag.dot(color),
                        None => tag.icon(LucideIcon::Tag),
                    })
                    .when(!busy, |tag| {
                        tag.on_remove(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.toggle_label(&name, cx));
                        })
                    }),
            );
        }
        if let Some(milestone) = &extras.milestone {
            any = true;
            let this = this.clone();
            chips = chips.child(
                Tag::new("create-pull.milestone-chip", milestone.title.clone())
                    .icon(LucideIcon::Milestone)
                    .when(!busy, |tag| {
                        tag.on_remove(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.set_milestone(None, cx));
                        })
                    }),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(buttons)
                .when(any, |this| this.child(chips))
                .into_any_element(),
        )
    }

    fn render_form(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let busy = matches!(self.phase, Phase::Pushing | Phase::Creating);
        let can_attach = self.can_attach();
        let view = cx.entity();
        let (remote, fork) = self.head_remote(cx);
        let pushes = self.head.as_deref().is_some_and(|head| {
            self.model
                .read(cx)
                .snapshot()
                .is_some_and(|s| needs_push(s, &remote, head))
        });
        let from = fork.map_or_else(String::new, |fork| format!(" from your fork {fork}"));
        let description = match &self.head {
            Some(head) if pushes => format!(
                "Pushes {head} to {remote}, then opens a pull request on {}{from}.",
                self.target.full_name
            ),
            Some(_) => format!("Opens a pull request on {}{from}.", self.target.full_name),
            None => "Switch to a branch with commits to open a pull request.".to_owned(),
        };
        let label = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(c.muted_foreground)
                .child(text)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(cx.listener(Self::on_send_key))
            .child(dialog_title("create-pull.title", cx).child("New Pull Request"))
            .child(dialog_description("create-pull.description", cx).child(description))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(label("Merge into"))
                            .child(Input::new(&self.base).aria_label("Base branch")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(label("From"))
                            .child(
                                div()
                                    .h(px(32.))
                                    .px(px(10.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(8.))
                                    .bg(c.muted)
                                    .text_sm()
                                    .font_family(theme.fonts.mono.clone())
                                    .truncate()
                                    .child(self.head.clone().unwrap_or_else(|| "—".into())),
                            ),
                    ),
            )
            .when_some(
                self.stacked_on
                    .clone()
                    .filter(|below| Self::value(&self.base, cx) == *below),
                |this, below| {
                    this.child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(6.))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::Layers)
                                    .size(px(12.))
                                    .text_color(c.muted_foreground),
                            )
                            .child(div().flex_1().min_w_0().child(format!(
                                "Stacked on {below}, so it merges into that branch first."
                            ))),
                    )
                },
            )
            .child(label("Title"))
            .child(Input::new(&self.title).aria_label("Title"))
            .child(label("Description"))
            .when(!self.templates.is_empty(), |this| {
                this.child(div().flex().child(templates::picker(
                    &self.template_menu,
                    self.template.and_then(|i| self.templates.get(i)),
                    &theme,
                )))
            })
            .child({
                let description = div().id("create-pull.body").child(
                    Textarea::new(&self.body).aria_label("Description").when(
                        can_attach,
                        |textarea| {
                            let view = view.clone();
                            textarea.on_paste(move |item, window, cx| {
                                let Some(paths) = attach::pasted_files(item) else {
                                    return false;
                                };
                                view.update(cx, |this, cx| this.attach_files(paths, window, cx));
                                true
                            })
                        },
                    ),
                );
                if can_attach {
                    description.on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                        this.attach_files(paths.paths().to_vec(), window, cx);
                    }))
                } else {
                    description
                }
            })
            .when(can_attach, |this| {
                this.child(div().flex().child(attach::button(
                    "create-pull.attach",
                    self.uploading,
                    cx.listener(|this, _, window, cx| this.pick_files(window, cx)),
                    cx,
                )))
            })
            .children(self.render_pickers(busy, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_sm()
                    .child(
                        Checkbox::new("create-pull.draft")
                            .checked(self.draft)
                            .aria_label("Create as draft")
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.set_draft(*checked, cx);
                            })),
                    )
                    .child("Create as draft"),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("create-pull.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .disabled(busy)
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(CreatePullEvent::Dismissed)),
                            ),
                    )
                    .child(
                        Button::new("create-pull.confirm")
                            .label(match self.phase {
                                Phase::Pushing => "Pushing…",
                                Phase::Creating => "Creating…",
                                _ if pushes => "Push and Create",
                                _ => "Create Pull Request",
                            })
                            .disabled(!self.can_submit(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
            .into_any_element()
    }
}

impl Render for CreatePullSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let Phase::Done(pull) = self.phase.clone() else {
            return self.render_form(cx);
        };
        let web = pull.web_url.clone();
        let c = &theme.colors;
        let unapplied =
            (!self.unapplied.is_empty()).then(|| {
                let mut column = div().flex().flex_col().gap(px(4.)).text_xs();
                for (part, error) in &self.unapplied {
                    column = column.child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(6.))
                            .text_color(c.destructive)
                            .child(
                                lucide(LucideIcon::TriangleAlert)
                                    .size(px(12.))
                                    .text_color(c.destructive),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(format!("Couldn't set {}: {error}", part.noun())),
                            ),
                    );
                }
                column.child(div().text_color(c.muted_foreground).child(
                    if self.unapplied.len() == 1 {
                        "Try again, or set it in the pull request."
                    } else {
                        "Try again, or set them in the pull request."
                    },
                ))
            });
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                dialog_title("create-pull.done.title", cx)
                    .child(format!("Opened #{}", pull.number)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(format!("{} → {}: {}", pull.head, pull.base, pull.title)),
            )
            .children(unapplied)
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("create-pull.web")
                            .variant(ButtonVariant::Outline)
                            .label("Open in Browser")
                            .on_click(move |_, _, cx| cx.open_url(&web)),
                    )
                    .when(!self.unapplied.is_empty(), |this| {
                        this.child(
                            Button::new("create-pull.retry")
                                .variant(ButtonVariant::Outline)
                                .label(if self.applying {
                                    "Trying…"
                                } else {
                                    "Try Again"
                                })
                                .disabled(self.applying)
                                .on_click(cx.listener(|this, _, _, cx| this.retry_extras(cx))),
                        )
                    })
                    .child(
                        Button::new("create-pull.done").label("Done").on_click(
                            cx.listener(|_, _, _, cx| cx.emit(CreatePullEvent::Dismissed)),
                        ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{BoxFuture, HttpClient, Person, ProviderKind, Request, Response};

    use super::{
        Extra, Extras, Pickers, assignee_choices, reviewer_choices, stacked_base, title_from_branch,
    };

    struct Offline;

    impl HttpClient for Offline {
        fn send(&self, _: Request) -> BoxFuture<'_, Result<Response, String>> {
            Box::pin(async { Err("offline".to_owned()) })
        }
    }

    #[test]
    fn each_provider_offers_the_pickers_it_can_set() {
        let pickers = |kind, host| Pickers::of(&*crate::accounts::provider(kind, host, Offline));
        let all = Pickers {
            reviewers: true,
            assignees: true,
            labels: true,
            milestone: true,
        };
        assert_eq!(pickers(ProviderKind::GitHub, "github.com"), all);
        assert_eq!(pickers(ProviderKind::GitLab, "gitlab.com"), all);
        assert_eq!(
            pickers(ProviderKind::Bitbucket, "bitbucket.org"),
            Pickers {
                reviewers: true,
                ..Pickers::default()
            }
        );
        assert_eq!(
            pickers(ProviderKind::AzureDevOps, "dev.azure.com/acme"),
            Pickers {
                reviewers: true,
                ..Pickers::default()
            }
        );
    }

    fn person(username: &str) -> Person {
        Person {
            username: username.to_owned(),
            ..Person::default()
        }
    }

    #[test]
    fn code_owners_come_first_and_the_author_never_reviews() {
        let candidates = [person("ada"), person("linus"), person("grace")];
        let names = |people: Vec<Person>| -> Vec<String> {
            people.into_iter().map(|p| p.username).collect()
        };
        assert_eq!(
            names(reviewer_choices(
                &candidates,
                &["grace".into(), "ken".into(), "Ada".into()],
                "ada"
            )),
            ["grace", "ken", "linus"]
        );
        assert_eq!(
            names(assignee_choices(&candidates, "grace")),
            ["grace", "ada", "linus"]
        );
        assert_eq!(names(assignee_choices(&[], "grace")), ["grace"]);
    }

    #[test]
    fn only_what_was_chosen_is_set() {
        let extras = Extras {
            reviewers: vec!["grace".into()],
            labels: vec!["bug".into()],
            ..Extras::default()
        };
        assert_eq!(extras.parts(), [Extra::Reviewers, Extra::Labels]);
        assert_eq!(extras.only(&[Extra::Labels]).parts(), [Extra::Labels]);
        assert_eq!(Extras::default().parts(), []);
    }

    #[test]
    fn a_stacked_branch_merges_into_the_one_below() {
        let git = bonsai_git::Git::locate(None).unwrap();
        let run = |dir: &std::path::Path, args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir))
                .unwrap();
        };
        let remote = tempfile::tempdir().unwrap();
        run(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = bonsai_git::Repository::init(&git, root, Some("main")).unwrap();
        for (key, value) in [
            ("user.name", "Ada"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            run(root, &["config", key, value]);
        }
        run(
            root,
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );
        run(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
        run(root, &["push", "-q", "-u", "origin", "main"]);
        run(root, &["switch", "-q", "-c", "part-1"]);
        run(root, &["commit", "-q", "--allow-empty", "-m", "part 1"]);
        run(root, &["switch", "-q", "-c", "part-2"]);
        run(root, &["commit", "-q", "--allow-empty", "-m", "part 2"]);

        let stack = repository.branch_stack("part-2", "origin/main").unwrap();
        // part-1 isn't on the remote yet, so it can't be the base.
        let snapshot = repository.snapshot().unwrap();
        assert_eq!(stacked_base(&snapshot, "origin", "part-2", &stack), None);

        run(root, &["push", "-q", "-u", "origin", "part-1:stack/one"]);
        let snapshot = repository.snapshot().unwrap();
        assert_eq!(
            stacked_base(&snapshot, "origin", "part-2", &stack).as_deref(),
            Some("stack/one")
        );
        assert_eq!(stacked_base(&snapshot, "fork", "part-2", &stack), None);
        // The lowest branch merges into the main branch as usual.
        assert_eq!(stacked_base(&snapshot, "origin", "part-1", &stack), None);
    }

    #[test]
    fn titles_come_from_branch_names() {
        assert_eq!(title_from_branch("feature/sync-bar"), "Sync bar");
        assert_eq!(title_from_branch("fix_empty_repo"), "Fix empty repo");
        assert_eq!(title_from_branch("main"), "Main");
        assert_eq!(title_from_branch(""), "");
    }
}
