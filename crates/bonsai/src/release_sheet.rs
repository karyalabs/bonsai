//! The Create Release sheet: publishes a release on GitHub or GitLab for a
//! tag, with notes drafted from the commits since the previous tag. The tag
//! is pushed first, so the release always points at the commit it names.

use std::sync::Arc;

use bonsai_git::Repository;
use bonsai_keychain::Secret;
use bonsai_providers::{HttpClient, NewRelease, Release};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::{Accounts, provider},
    hosted::Target,
    ui::{
        button::{Button, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        switch::Switch,
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
    },
};

pub enum ReleaseEvent {
    Dismissed,
    ManageAccounts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Form,
    /// Pushing the tag, then publishing.
    Working(SharedString),
    Done(Box<Release>),
}

pub struct ReleaseSheet {
    tag: String,
    /// Where the release goes, or why there is nowhere: no hosted remote,
    /// or no account for its host.
    target: Result<Target, SharedString>,
    token: Option<Secret>,
    repository: Repository,
    client: Arc<dyn HttpClient>,
    title: Entity<InputState>,
    notes: Entity<TextareaState>,
    draft: bool,
    prerelease: bool,
    phase: Phase,
    error: Option<SharedString>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReleaseEvent> for ReleaseSheet {}

impl ReleaseSheet {
    pub fn new(
        tag: String,
        target: Result<Target, SharedString>,
        repository: Repository,
        accounts: &Accounts,
        client: Arc<dyn HttpClient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Release title");
            input.set_value(tag.clone(), window, cx);
            input
        });
        let notes = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(10)
                .placeholder("Release notes (Markdown)")
        });
        let subscriptions = vec![cx.subscribe(&title, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })];
        let token = target.as_ref().ok().and_then(|target| {
            accounts
                .token(&target.connected)
                .or_else(|| crate::http::replaying().then(|| Secret::new("")))
        });
        let mut this = Self {
            tag,
            target,
            token,
            repository,
            client,
            title,
            notes,
            draft: false,
            prerelease: false,
            phase: Phase::Form,
            error: None,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.draft_notes(window, cx);
        this
    }

    /// Fills the notes with the commits since the previous tag.
    fn draft_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repository = self.repository.clone();
        let tag = self.tag.clone();
        let task = cx.background_spawn(async move { repository.release_draft(&tag) });
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let Ok(draft) = task.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                // Leave notes the person already started alone.
                if this.notes.read(cx).value().trim().is_empty() {
                    let text = draft.markdown();
                    this.notes
                        .update(cx, |notes, cx| notes.set_value(text, window, cx));
                }
                cx.notify();
            });
        }));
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
    pub fn notes(&self, cx: &gpui_kit::App) -> String {
        self.notes.read(cx).value().to_string()
    }

    /// Whether the host takes drafts and pre-releases.
    fn flags(&self) -> bool {
        self.target.as_ref().is_ok_and(|target| {
            provider(
                target.connected.account.kind,
                &target.connected.account.host,
                self.client.clone(),
            )
            .release_flags()
        })
    }

    #[must_use]
    pub fn can_submit(&self, cx: &gpui_kit::App) -> bool {
        self.phase == Phase::Form
            && self.target.is_ok()
            && !self.title.read(cx).value().trim().is_empty()
    }

    pub fn set_draft(&mut self, draft: bool, cx: &mut Context<Self>) {
        self.draft = draft;
        cx.notify();
    }

    pub fn set_prerelease(&mut self, prerelease: bool, cx: &mut Context<Self>) {
        self.prerelease = prerelease;
        cx.notify();
    }

    /// Pushes the tag, then publishes the release.
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let Ok(target) = self.target.clone() else {
            return;
        };
        let Some(token) = self.token.clone() else {
            self.error = Some("This account has no token. Sign in again in Accounts.".into());
            cx.notify();
            return;
        };
        let flags = self.flags();
        let new = NewRelease {
            tag: self.tag.clone(),
            name: self.title.read(cx).value().trim().to_owned(),
            body: self.notes.read(cx).value().trim().to_owned(),
            draft: flags && self.draft,
            prerelease: flags && self.prerelease,
        };
        let provider = provider(
            target.connected.account.kind,
            &target.connected.account.host,
            self.client.clone(),
        );
        let api = target.connected.api_token(&token);
        let repository = self.repository.clone();
        let (remote, tag) = (target.remote.clone(), self.tag.clone());
        self.phase = Phase::Working(format!("Pushing {tag} to {remote}…").into());
        self.error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let pushed = cx
                .background_spawn(async move { repository.push_tag(&remote, &tag) })
                .await;
            if let Err(error) = pushed {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(
                        format!("Bonsai could not push the tag, so nothing was published. {error}")
                            .into(),
                    );
                    this.phase = Phase::Form;
                    cx.notify();
                });
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.phase = Phase::Working("Publishing the release…".into());
                cx.notify();
            });
            let result = provider.create_release(&api, &target.full_name, &new).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(release) => this.phase = Phase::Done(Box::new(release)),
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

    fn render_unavailable(
        &self,
        reason: SharedString,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_title("release.title", cx).child(format!("Release {}", self.tag)))
            .child(dialog_description("release.description", cx).child(reason))
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("release.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ReleaseEvent::Dismissed))),
                    )
                    .child(Button::new("release.accounts").label("Accounts…").on_click(
                        cx.listener(|_, _, _, cx| {
                            cx.emit(ReleaseEvent::ManageAccounts);
                        }),
                    )),
            )
            .into_any_element()
    }
}

impl Render for ReleaseSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let target = match self.target.clone() {
            Ok(target) => target,
            Err(reason) => return self.render_unavailable(reason, cx),
        };
        let host = target.connected.account.kind.name();
        if let Phase::Done(release) = self.phase.clone() {
            let web = release.web_url.clone();
            return div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(dialog_title("release.done.title", cx).child(format!(
                    "{} {}",
                    if self.draft && self.flags() {
                        "Saved a draft of"
                    } else {
                        "Published"
                    },
                    release.name
                )))
                .child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(format!("On {} for tag {}.", target.full_name, release.tag)),
                )
                .child(
                    dialog_footer(cx)
                        .child(
                            Button::new("release.web")
                                .variant(ButtonVariant::Outline)
                                .label("Open in Browser")
                                .on_click(move |_, _, cx| cx.open_url(&web)),
                        )
                        .child(
                            Button::new("release.done").label("Done").on_click(
                                cx.listener(|_, _, _, cx| cx.emit(ReleaseEvent::Dismissed)),
                            ),
                        ),
                )
                .into_any_element();
        }
        let working = match &self.phase {
            Phase::Working(message) => Some(message.clone()),
            _ => None,
        };
        let flags = self.flags();
        let toggle = |id: &'static str, label: &'static str, on: bool, detail: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    Switch::new(id)
                        .checked(on)
                        .aria_label(label)
                        .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                            if id == "release.draft" {
                                this.set_draft(*checked, cx);
                            } else {
                                this.set_prerelease(*checked, cx);
                            }
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().child(label))
                        .child(div().text_xs().text_color(c.muted_foreground).child(detail)),
                )
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_title("release.title", cx).child(format!("Release {}", self.tag)))
            .child(dialog_description("release.description", cx).child(format!(
                "Pushes {} to {} if it isn't there yet, then publishes a release on {host} for {}.",
                self.tag, target.remote, target.full_name
            )))
            .child(Input::new(&self.title).aria_label("Release title"))
            .child(Textarea::new(&self.notes).aria_label("Release notes"))
            .when(flags, |this| {
                this.child(
                    div()
                        .flex()
                        .gap(px(24.))
                        .child(toggle(
                            "release.draft",
                            "Draft",
                            self.draft,
                            "Save it without publishing",
                        ))
                        .child(toggle(
                            "release.prerelease",
                            "Pre-release",
                            self.prerelease,
                            "Mark it as not ready for production",
                        )),
                )
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx)
                    .when_some(working.clone(), |this, message| {
                        this.child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(message),
                        )
                    })
                    .child(
                        Button::new("release.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .disabled(working.is_some())
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ReleaseEvent::Dismissed))),
                    )
                    .child(
                        Button::new("release.confirm")
                            .label(if self.draft && flags {
                                "Save Draft"
                            } else {
                                "Publish Release"
                            })
                            .disabled(!self.can_submit(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use bonsai_git::Git;
    use bonsai_keychain::{MemoryStore, TokenStore};
    use bonsai_providers::{Account, BoxFuture, ProviderKind, Request, Response};
    use gpui_kit::TestAppContext;

    use super::*;
    use crate::accounts::{Connected, SignInMethod, accounts_path};

    /// Answers a release POST and keeps what was sent.
    struct FakeGitHub(Mutex<Vec<Request>>);

    impl HttpClient for FakeGitHub {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.0.lock().unwrap().push(request);
            Box::pin(async {
                Ok(Response {
                    status: 201,
                    headers: Vec::new(),
                    body: br#"{"tag_name":"v1.1.0","name":"One point one","html_url":"https://github.com/ada/engine/releases/tag/v1.1.0"}"#.to_vec(),
                })
            })
        }
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(dir))
            .unwrap();
    }

    #[gpui_kit::test]
    fn pushes_the_tag_and_publishes_with_drafted_notes(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let (work, remote) = (dir.path().join("work"), dir.path().join("remote.git"));
        std::fs::create_dir_all(&work).unwrap();
        git(dir.path(), &["init", "-q", "--bare", "remote.git"]);
        let repository =
            Repository::init(&Git::locate(None).unwrap(), &work, Some("main")).unwrap();
        for args in [
            &["config", "user.name", "Ada Lovelace"][..],
            &["config", "user.email", "ada@example.com"],
            &["config", "commit.gpgsign", "false"],
            &["config", "tag.gpgsign", "false"],
            &["remote", "add", "origin", remote.to_str().unwrap()],
            &["commit", "-q", "--allow-empty", "-m", "Start"],
            &["tag", "v1.0.0"],
            &["commit", "-q", "--allow-empty", "-m", "Add export"],
            &["tag", "v1.1.0"],
        ] {
            git(&work, args);
        }
        let connected = Connected {
            account: Account {
                kind: ProviderKind::GitHub,
                host: "github.com".to_owned(),
                api_url: "https://api.github.com".to_owned(),
                username: "ada".to_owned(),
                display_name: None,
                avatar_url: None,
            },
            method: SignInMethod::Token,
        };
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(dir.path()), store);
        accounts.add(connected.clone(), &Secret::new("t")).unwrap();
        let target = Target {
            remote: "origin".to_owned(),
            host: "github.com".to_owned(),
            full_name: "ada/engine".to_owned(),
            connected,
        };
        let client = Arc::new(FakeGitHub(Mutex::new(Vec::new())));
        let http: Arc<dyn HttpClient> = client.clone();
        let (sheet, cx) = cx.add_window_view(|window, cx| {
            ReleaseSheet::new(
                "v1.1.0".to_owned(),
                Ok(target),
                repository,
                &accounts,
                http,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, cx| {
            let notes = sheet.notes(cx);
            assert!(notes.starts_with("## Changes since v1.0.0"), "{notes}");
            assert!(notes.contains("- Add export ("));
            assert!(sheet.can_submit(cx));
        });
        sheet.update(cx, |sheet, cx| {
            sheet.set_prerelease(true, cx);
            sheet.submit(cx);
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert!(
                matches!(sheet.phase(), Phase::Done(_)),
                "{:?}",
                sheet.error()
            );
        });
        // The tag reached the remote before the release was asked for.
        git(
            &remote,
            &["rev-parse", "--verify", "-q", "refs/tags/v1.1.0"],
        );
        let requests = client.0.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].url.ends_with("/repos/ada/engine/releases"));
        let sent: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(sent["prerelease"], true);
        assert_eq!(sent["name"], "v1.1.0");
    }

    #[gpui_kit::test]
    fn explains_when_there_is_nowhere_to_publish(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        let accounts = Accounts::load(accounts_path(dir.path()), Arc::new(MemoryStore::default()));
        let (sheet, cx) = cx.add_window_view(|window, cx| {
            ReleaseSheet::new(
                "v1".to_owned(),
                Err("No remote.".into()),
                repository,
                &accounts,
                Arc::new(FakeGitHub(Mutex::new(Vec::new()))),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, cx| assert!(!sheet.can_submit(cx)));
    }
}
