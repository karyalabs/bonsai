//! The New Pull Request sheet (CONTEXT.md: Pull request): pick the base,
//! write a title and description, and create it on the provider. A branch
//! with commits the remote lacks is pushed first, with its upstream set.

use std::sync::Arc;

use bonsai_git::{Head, PushRequest, Snapshot};
use bonsai_keychain::Secret;
use bonsai_providers::{HttpClient, NewPullRequest, PullRequest};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::{Accounts, provider},
    hosted::Target,
    repository::{RepositoryEvent, RepositoryModel},
    templates::{self, Template},
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        menu::MenuState,
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
    },
};

pub enum CreatePullEvent {
    Dismissed,
    /// Created; the list shows it.
    Created(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Form,
    Pushing,
    Creating,
    Done(Box<PullRequest>),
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
            let (host, full_name) = remote
                .fetch_url
                .as_deref()
                .and_then(bonsai_providers::hosted_repository)?;
            let (owner, _) = full_name.split_once('/')?;
            (host.eq_ignore_ascii_case(&target.host)
                && owner.eq_ignore_ascii_case(me)
                && !full_name.eq_ignore_ascii_case(&target.full_name))
            .then_some((remote.name.as_str(), full_name))
        })
        .collect();
    let tracked = snapshot
        .branches
        .iter()
        .find(|b| b.name == head)
        .and_then(|b| b.upstream.as_ref())
        .map(|upstream| upstream.name.as_str());
    let fork = forks
        .iter()
        .find(|(remote, _)| tracked.is_some_and(|t| t.starts_with(&format!("{remote}/"))))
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
    let tracked = snapshot
        .branches
        .iter()
        .find(|b| b.name == head)
        .and_then(|b| b.upstream.as_ref());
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
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CreatePullEvent> for CreatePullSheet {}

impl CreatePullSheet {
    pub fn new(
        model: Entity<RepositoryModel>,
        target: Target,
        accounts: &Accounts,
        client: Arc<dyn HttpClient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = model.read(cx).snapshot().cloned();
        let head = match snapshot.as_ref().map(|s| &s.head) {
            Some(Head::Branch { name, oid: Some(_) }) => Some(name.clone()),
            _ => None,
        };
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
                head.as_deref().map(title_from_branch).unwrap_or_default(),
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
        subscriptions.push(
            cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
                if let RepositoryEvent::OperationFinished { name, error, .. } = event
                    && this.push.as_ref() == Some(name)
                {
                    this.push = None;
                    match error {
                        None => this.create(cx),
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
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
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
                cx.notify();
            });
        }));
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

    #[must_use]
    pub fn can_submit(&self, cx: &gpui_kit::App) -> bool {
        let base = Self::value(&self.base, cx);
        self.phase == Phase::Form
            && self.head.as_deref().is_some_and(|head| head != base)
            && !base.is_empty()
            && !Self::value(&self.title, cx).is_empty()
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
        let name: SharedString = format!("Push {head}").into();
        self.push = Some(name.clone());
        self.phase = Phase::Pushing;
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    repository.push(
                        &PushRequest::new(remote, head).set_upstream(),
                        Some(progress),
                        Some(cancel),
                    )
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
        let provider = provider(
            connected.account.kind,
            &connected.account.host,
            self.client.clone(),
        );
        let api = connected.api_token(&token);
        let full_name = self.target.full_name.clone();
        self.phase = Phase::Creating;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.create_pull_request(&api, &full_name, &new).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(pull) => {
                        cx.emit(CreatePullEvent::Created(pull.number));
                        this.phase = Phase::Done(Box::new(pull));
                    }
                    Err(error) => {
                        this.error = Some(error.to_string().into());
                        this.phase = Phase::Form;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_form(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let busy = matches!(self.phase, Phase::Pushing | Phase::Creating);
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
            .child(Textarea::new(&self.body).aria_label("Description"))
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
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("create-pull.web")
                            .variant(ButtonVariant::Outline)
                            .label("Open in Browser")
                            .on_click(move |_, _, cx| cx.open_url(&web)),
                    )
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
    use super::{stacked_base, title_from_branch};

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
