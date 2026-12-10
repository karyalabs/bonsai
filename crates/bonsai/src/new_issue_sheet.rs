//! The New Issue sheet: a title and a Markdown description, created on the
//! repository's hosted remote.

use std::sync::Arc;

use bonsai_keychain::Secret;
use bonsai_providers::{AttachTo, HttpClient, Issue, ItemKind, NewIssue};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, ExternalPaths, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::{Accounts, account_provider},
    attach::{self, AttachSession, Finished},
    hosted::Target,
    templates::{self, Template},
    ui::{
        button::{Button, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        menu::MenuState,
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
    },
};

pub enum NewIssueEvent {
    Dismissed,
    /// The issue is open: as the host answered.
    Created(Box<Issue>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Form,
    Creating,
    Done(Box<Issue>),
}

pub struct NewIssueSheet {
    target: Target,
    token: Option<Secret>,
    client: Arc<dyn HttpClient>,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    /// The repository's issue templates, and the one in use.
    templates: Vec<Template>,
    template: Option<usize>,
    template_menu: Entity<MenuState>,
    phase: Phase,
    error: Option<SharedString>,
    /// Files being attached to the description.
    uploading: usize,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NewIssueEvent> for NewIssueSheet {}

impl NewIssueSheet {
    pub fn new(
        target: Target,
        accounts: &Accounts,
        client: Arc<dyn HttpClient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Title"));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(8)
                .placeholder("Description (Markdown)")
        });
        let subscriptions =
            vec![
                cx.subscribe(&title, |this, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => this.submit(cx),
                    _ => {}
                }),
            ];
        let token = accounts
            .token(&target.connected)
            .or_else(|| crate::http::replaying().then(|| Secret::new("")));
        Self {
            target,
            token,
            client,
            title,
            body,
            templates: Vec::new(),
            template: None,
            template_menu: cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(300.))),
            phase: Phase::Form,
            error: None,
            uploading: 0,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        }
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
            "new-issue.template",
            &self.templates,
            cx.entity().downgrade(),
            Self::use_template,
            cx,
        );
        if !self.templates.is_empty() {
            self.use_template(0, window, cx);
        }
    }

    /// Starts the description (and an empty title) from a template.
    pub fn use_template(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(template) = self.templates.get(index).cloned() else {
            return;
        };
        // A title still as the last template left it follows the new one.
        let current = self.title.read(cx).value().to_string();
        let untouched = current.trim().is_empty()
            || self
                .template
                .and_then(|i| self.templates.get(i))
                .and_then(|t| t.title.as_deref())
                .is_some_and(|title| title == current);
        self.template = Some(index);
        self.body
            .update(cx, |input, cx| input.set_value(template.body, window, cx));
        if untouched {
            let title = template.title.unwrap_or_default();
            self.title
                .update(cx, |input, cx| input.set_value(title, window, cx));
        }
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

    #[must_use]
    pub fn title_input(&self) -> &Entity<InputState> {
        &self.title
    }

    #[must_use]
    pub fn can_submit(&self, cx: &gpui_kit::App) -> bool {
        self.phase == Phase::Form
            && self.uploading == 0
            && !self.title.read(cx).value().trim().is_empty()
    }

    /// Whether files can be attached to the description: on hosts that
    /// take them before the issue exists.
    #[must_use]
    pub fn can_attach(&self) -> bool {
        account_provider(&self.target.connected.account, self.client.clone())
            .can_upload_attachments(AttachTo::New(ItemKind::Issue))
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
            to: AttachTo::New(ItemKind::Issue),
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

    /// ⌘Enter in the sheet's boxes opens the issue, as Create Issue does
    /// when it can be pressed; it never reaches the app's Commit.
    fn on_send_key(&mut self, _: &crate::commands::Commit, _: &mut Window, cx: &mut Context<Self>) {
        if self.can_submit(cx) {
            self.submit(cx);
        }
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let Some(token) = self.token.clone() else {
            self.error = Some("This account has no token. Sign in again in Accounts.".into());
            cx.notify();
            return;
        };
        let new = NewIssue {
            title: self.title.read(cx).value().trim().to_owned(),
            body: self.body.read(cx).value().trim().to_owned(),
        };
        let connected = &self.target.connected;
        let provider = account_provider(&connected.account, self.client.clone());
        let api = connected.api_token(&token);
        let full_name = self.target.full_name.clone();
        self.phase = Phase::Creating;
        self.error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.create_issue(&api, &full_name, &new).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(issue) => {
                        let issue = Box::new(issue);
                        cx.emit(NewIssueEvent::Created(issue.clone()));
                        this.phase = Phase::Done(issue);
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
}

impl Render for NewIssueSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        if let Phase::Done(issue) = self.phase.clone() {
            let web = issue.web_url.clone();
            return div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    dialog_title("new-issue.done.title", cx)
                        .child(format!("Opened #{}", issue.number)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(issue.title.clone()),
                )
                .child(
                    dialog_footer(cx)
                        .child(
                            Button::new("new-issue.web")
                                .variant(ButtonVariant::Outline)
                                .label("Open in Browser")
                                .on_click(move |_, _, cx| cx.open_url(&web)),
                        )
                        .child(Button::new("new-issue.done").label("Done").on_click(
                            cx.listener(|_, _, _, cx| cx.emit(NewIssueEvent::Dismissed)),
                        )),
                )
                .into_any_element();
        }
        let creating = self.phase == Phase::Creating;
        let can_attach = self.can_attach();
        let view = cx.entity();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(cx.listener(Self::on_send_key))
            .child(dialog_title("new-issue.title", cx).child("New Issue"))
            .child(
                dialog_description("new-issue.description", cx)
                    .child(format!("Opens an issue on {}.", self.target.full_name)),
            )
            .child(Input::new(&self.title).aria_label("Title"))
            .when(!self.templates.is_empty(), |this| {
                this.child(div().flex().child(templates::picker(
                    &self.template_menu,
                    self.template.and_then(|i| self.templates.get(i)),
                    &theme,
                )))
            })
            .child({
                let description = div().id("new-issue.body").child(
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
                    "new-issue.attach",
                    self.uploading,
                    cx.listener(|this, _, window, cx| this.pick_files(window, cx)),
                    cx,
                )))
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("new-issue.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .disabled(creating)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(NewIssueEvent::Dismissed))),
                    )
                    .child(
                        Button::new("new-issue.confirm")
                            .label(if creating {
                                "Creating…"
                            } else {
                                "Create Issue"
                            })
                            .disabled(!self.can_submit(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
            .into_any_element()
    }
}
