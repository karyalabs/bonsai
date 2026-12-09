//! The Create Release sheet: publishes a release on GitHub, GitLab or Gitea
//! for a tag, with notes drafted from the commits since the previous tag.
//! The tag is pushed first, so the release always points at the commit it
//! names. The same sheet edits a release: its title, notes and, where the
//! host has them, its draft and pre-release flags, which publishes a draft.
//! Generate Notes asks the host to write the notes (GitHub), or lists the
//! commits since the previous tag.

use std::sync::Arc;

use bonsai_git::Repository;
use bonsai_keychain::Secret;
use bonsai_providers::{HttpClient, NewRelease, Provider, Release, ReleaseEdit};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::{Accounts, account_provider},
    hosted::Target,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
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
    /// The host has the release as this now: published or edited.
    Saved(Box<Release>),
}

/// What the sheet does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Pushes the tag and publishes a new release.
    Create,
    /// Edits this release on the host.
    Edit(Box<Release>),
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
    mode: Mode,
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
    /// Said after Generate Notes, such as why the commits were listed.
    notice: Option<SharedString>,
    generating: bool,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReleaseEvent> for ReleaseSheet {}

impl ReleaseSheet {
    /// Create Release for `tag`.
    pub fn new(
        tag: String,
        target: Result<Target, SharedString>,
        repository: Repository,
        accounts: &Accounts,
        client: Arc<dyn HttpClient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(
            tag,
            Mode::Create,
            target,
            repository,
            accounts,
            client,
            window,
            cx,
        );
        this.draft_notes(window, cx);
        this
    }

    /// Edit Release for a release the host has.
    pub fn edit(
        release: Release,
        target: Result<Target, SharedString>,
        repository: Repository,
        accounts: &Accounts,
        client: Arc<dyn HttpClient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(
            release.tag.clone(),
            Mode::Edit(Box::new(release.clone())),
            target,
            repository,
            accounts,
            client,
            window,
            cx,
        );
        this.title.update(cx, |title, cx| {
            title.set_value(release.name.clone(), window, cx);
        });
        this.notes.update(cx, |notes, cx| {
            notes.set_value(release.body.clone(), window, cx);
        });
        this.draft = release.draft;
        this.prerelease = release.prerelease;
        this
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        tag: String,
        mode: Mode,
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
        Self {
            tag,
            mode,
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
            notice: None,
            generating: false,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        }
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

    /// Replaces the notes: the host writes them where it can (GitHub),
    /// otherwise they list the commits since the previous tag, as they also
    /// do when the host can't.
    pub fn generate_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.generating || self.phase != Phase::Form {
            return;
        }
        let host = self.target.as_ref().ok().and_then(|target| {
            let provider = self.provider(target);
            let token = self.token.as_ref()?;
            provider.can_generate_release_notes().then(|| {
                (
                    provider,
                    target.connected.api_token(token),
                    target.full_name.clone(),
                )
            })
        });
        let repository = self.repository.clone();
        let tag = self.tag.clone();
        self.generating = true;
        self.error = None;
        self.notice = None;
        cx.notify();
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let mut host_failed = None;
            if let Some((provider, api, full_name)) = host {
                match provider
                    .generate_release_notes(&api, &full_name, &tag)
                    .await
                {
                    Ok(text) => {
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.generating = false;
                            this.set_notes(text, window, cx);
                        });
                        return;
                    }
                    Err(error) => host_failed = Some((provider.kind().name(), error.to_string())),
                }
            }
            let draft = {
                let tag = tag.clone();
                cx.background_spawn(async move { repository.release_draft(&tag) })
                    .await
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.generating = false;
                let because = host_failed.map_or_default(|(host, error)| {
                    format!("{host} could not write notes: {error} ")
                });
                match draft {
                    Ok(draft) if !draft.lines.is_empty() => {
                        this.set_notes(draft.markdown(), window, cx);
                        if !because.is_empty() {
                            this.notice = Some(
                                format!("{because}These list the commits since the previous tag.")
                                    .into(),
                            );
                        }
                    }
                    Ok(draft) => {
                        this.error = Some(
                            format!(
                                "{because}There are no commits in {tag} since {}.",
                                draft.previous.as_deref().unwrap_or("the start")
                            )
                            .into(),
                        );
                    }
                    Err(error) => {
                        this.error = Some(
                            format!("{because}Bonsai could not list the commits in {tag}. {error}")
                                .into(),
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    fn set_notes(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.notes
            .update(cx, |notes, cx| notes.set_value(text, window, cx));
        cx.notify();
    }

    #[must_use]
    pub fn is_generating(&self) -> bool {
        self.generating
    }

    #[must_use]
    pub fn mode(&self) -> &Mode {
        &self.mode
    }

    #[must_use]
    pub fn notice(&self) -> Option<&SharedString> {
        self.notice.as_ref()
    }

    fn provider(&self, target: &Target) -> Box<dyn Provider> {
        account_provider(&target.connected.account, self.client.clone())
    }

    /// Whether the host writes the notes itself.
    fn host_notes(&self) -> bool {
        self.target
            .as_ref()
            .is_ok_and(|target| self.provider(target).can_generate_release_notes())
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
        self.target
            .as_ref()
            .is_ok_and(|target| self.provider(target).release_flags())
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
        if let Mode::Edit(release) = &self.mode {
            let edit = ReleaseEdit {
                name: self.title.read(cx).value().trim().to_owned(),
                body: self.notes.read(cx).value().trim().to_owned(),
                draft: if flags { self.draft } else { release.draft },
                prerelease: if flags {
                    self.prerelease
                } else {
                    release.prerelease
                },
            };
            self.save(&target, &token, (**release).clone(), edit, cx);
            return;
        }
        let new = NewRelease {
            tag: self.tag.clone(),
            name: self.title.read(cx).value().trim().to_owned(),
            body: self.notes.read(cx).value().trim().to_owned(),
            draft: flags && self.draft,
            prerelease: flags && self.prerelease,
        };
        let provider = account_provider(&target.connected.account, self.client.clone());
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
                    Ok(release) => {
                        cx.emit(ReleaseEvent::Saved(Box::new(release.clone())));
                        this.phase = Phase::Done(Box::new(release));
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

    /// Saves an edit to a release on the host.
    fn save(
        &mut self,
        target: &Target,
        token: &Secret,
        release: Release,
        edit: ReleaseEdit,
        cx: &mut Context<Self>,
    ) {
        let provider = self.provider(target);
        let api = target.connected.api_token(token);
        let full_name = target.full_name.clone();
        self.phase = Phase::Working(
            if release.draft && !edit.draft {
                "Publishing the release…"
            } else {
                "Saving the release…"
            }
            .into(),
        );
        self.error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .update_release(&api, &full_name, &release, &edit)
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(saved) => {
                        cx.emit(ReleaseEvent::Saved(Box::new(saved.clone())));
                        this.phase = Phase::Done(Box::new(saved));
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

    /// The submit button's words.
    fn submit_label(&self) -> &'static str {
        let draft = self.draft && self.flags();
        match &self.mode {
            Mode::Create | Mode::Edit(_) if draft => "Save Draft",
            Mode::Create => "Publish Release",
            Mode::Edit(release) if release.draft && !draft => "Publish Release",
            Mode::Edit(_) => "Save Changes",
        }
    }

    /// The sheet's heading.
    fn heading(&self) -> String {
        match &self.mode {
            Mode::Create => format!("Release {}", self.tag),
            Mode::Edit(release) => format!("Edit {}", release.name),
        }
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
            .child(dialog_title("release.title", cx).child(self.heading()))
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
                    match &self.mode {
                        _ if release.draft => "Saved a draft of",
                        Mode::Edit(before) if before.draft => "Published",
                        Mode::Edit(_) => "Saved",
                        Mode::Create => "Published",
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
        let field_label = |text: &'static str| {
            div()
                .text_sm()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(text)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_title("release.title", cx).child(self.heading()))
            .child(
                dialog_description("release.description", cx).child(match &self.mode {
                    Mode::Create => format!(
                        "Pushes {} to {} if it isn't there yet, then publishes a release on {host} for {}.",
                        self.tag, target.remote, target.full_name
                    ),
                    Mode::Edit(_) => format!(
                        "Changes the release for tag {} on {host}, in {}.",
                        self.tag, target.full_name
                    ),
                }),
            )
            .child(field_label("Title"))
            .child(Input::new(&self.title).aria_label("Release title"))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(8.))
                    .pt(px(4.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(field_label("Release notes"))
                            .child(div().text_xs().text_color(c.muted_foreground).child(
                                if self.host_notes() {
                                format!(
                                    "{host} writes notes from pull requests merged since the last release."
                                )
                            } else {
                                "Notes list the commits since the previous tag."
                                    .to_owned()
                            },
                            )),
                    )
                    .child(
                        Button::new("release.generate")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Sparkles)
                                    .size(px(14.))
                                    .text_color(c.foreground),
                            )
                            .label(if self.generating {
                                "Generating…"
                            } else {
                                "Generate Notes"
                            })
                            .disabled(self.generating || working.is_some())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.generate_notes(window, cx);
                            })),
                    ),
            )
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
            .when_some(self.notice.clone(), |this, notice| {
                this.child(div().text_xs().text_color(c.muted_foreground).child(notice))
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
                            .label(self.submit_label())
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

    /// Answers every request with one status and body, and keeps them.
    struct Scripted {
        seen: Mutex<Vec<Request>>,
        status: u16,
        body: &'static str,
    }

    impl Scripted {
        fn new(status: u16, body: &'static str) -> Arc<Self> {
            Arc::new(Self {
                seen: Mutex::new(Vec::new()),
                status,
                body,
            })
        }
    }

    impl HttpClient for Scripted {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.seen.lock().unwrap().push(request);
            let response = Response {
                status: self.status,
                headers: Vec::new(),
                body: self.body.as_bytes().to_vec(),
            };
            Box::pin(async move { Ok(response) })
        }
    }

    /// A repository with tags v1.0.0 and v1.1.0, an account for `kind` and
    /// a target on its host.
    fn setup(
        dir: &std::path::Path,
        kind: ProviderKind,
        host: &str,
    ) -> (Repository, Accounts, Target) {
        let repository = Repository::init(&Git::locate(None).unwrap(), dir, Some("main")).unwrap();
        for args in [
            &["config", "user.name", "Ada Lovelace"][..],
            &["config", "user.email", "ada@example.com"],
            &["config", "commit.gpgsign", "false"],
            &["config", "tag.gpgsign", "false"],
            &["commit", "-q", "--allow-empty", "-m", "Start"],
            &["tag", "v1.0.0"],
            &["commit", "-q", "--allow-empty", "-m", "Add export"],
            &["tag", "v1.1.0"],
        ] {
            git(dir, args);
        }
        let connected = Connected {
            account: Account {
                kind,
                host: host.to_owned(),
                api_url: format!("https://{host}/api"),
                username: "ada".to_owned(),
                display_name: None,
                avatar_url: None,
            },
            method: SignInMethod::Token,
        };
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(dir), store);
        accounts.add(connected.clone(), &Secret::new("t")).unwrap();
        let target = Target {
            remote: "origin".to_owned(),
            host: host.to_owned(),
            full_name: "ada/engine".to_owned(),
            connected,
        };
        (repository, accounts, target)
    }

    fn draft_release() -> Release {
        Release {
            id: Some(70),
            tag: "v1.1.0".to_owned(),
            name: "One point one".to_owned(),
            body: "Old notes".to_owned(),
            draft: true,
            ..Release::default()
        }
    }

    #[gpui_kit::test]
    fn edits_and_publishes_a_draft_without_pushing(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let (repository, accounts, target) = setup(dir.path(), ProviderKind::GitHub, "github.com");
        let client = Scripted::new(
            200,
            r#"{"id":70,"tag_name":"v1.1.0","name":"One point one","body":"New notes","draft":false,"html_url":"https://github.com/ada/engine/releases/tag/v1.1.0"}"#,
        );
        let http: Arc<dyn HttpClient> = client.clone();
        let (sheet, cx) = cx.add_window_view(|window, cx| {
            ReleaseSheet::edit(
                draft_release(),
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
            // The release's own notes, not a draft from the commits.
            assert_eq!(sheet.notes(cx), "Old notes");
            assert_eq!(sheet.submit_label(), "Save Draft");
        });
        sheet.update_in(cx, |sheet, window, cx| {
            sheet.set_notes("New notes".to_owned(), window, cx);
            sheet.set_draft(false, cx);
            assert_eq!(sheet.submit_label(), "Publish Release");
            sheet.submit(cx);
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert!(
                matches!(sheet.phase(), Phase::Done(release) if !release.draft),
                "{:?}",
                sheet.error()
            );
        });
        let requests = client.seen.lock().unwrap();
        // No push (there is no remote): one PATCH to the release.
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, bonsai_providers::Method::Patch);
        assert!(requests[0].url.ends_with("/repos/ada/engine/releases/70"));
        let sent: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(sent["draft"], false);
        assert_eq!(sent["body"], "New notes");
        assert_eq!(sent["name"], "One point one");
    }

    #[gpui_kit::test]
    fn github_writes_the_notes(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let (repository, accounts, target) = setup(dir.path(), ProviderKind::GitHub, "github.com");
        let client = Scripted::new(
            200,
            r###"{"name":"v1.1.0","body":"## What's Changed\n* Export by @ada"}"###,
        );
        let http: Arc<dyn HttpClient> = client.clone();
        let (sheet, cx) = cx.add_window_view(|window, cx| {
            ReleaseSheet::edit(
                draft_release(),
                Ok(target),
                repository,
                &accounts,
                http,
                window,
                cx,
            )
        });
        sheet.update_in(cx, ReleaseSheet::generate_notes);
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, cx| {
            assert_eq!(sheet.notes(cx), "## What's Changed\n* Export by @ada");
            assert!(!sheet.is_generating());
            assert_eq!(sheet.notice(), None);
        });
        let requests = client.seen.lock().unwrap();
        assert!(requests[0].url.ends_with("/releases/generate-notes"));
    }

    #[gpui_kit::test]
    fn lists_commits_when_the_host_cannot_write_notes(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        // Gitea writes no notes: no request at all.
        let (repository, accounts, target) = setup(dir.path(), ProviderKind::Gitea, "codeberg.org");
        let client = Scripted::new(500, "{}");
        let http: Arc<dyn HttpClient> = client.clone();
        let (sheet, cx) = cx.add_window_view(|window, cx| {
            ReleaseSheet::edit(
                draft_release(),
                Ok(target),
                repository.clone(),
                &accounts,
                http,
                window,
                cx,
            )
        });
        sheet.update_in(cx, ReleaseSheet::generate_notes);
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, cx| {
            let notes = sheet.notes(cx);
            assert!(notes.starts_with("## Changes since v1.0.0"), "{notes}");
            assert!(notes.contains("- Add export ("));
        });
        assert!(client.seen.lock().unwrap().is_empty());
    }

    #[gpui_kit::test]
    fn falls_back_to_commits_when_github_fails(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let (repository, accounts, target) = setup(dir.path(), ProviderKind::GitHub, "github.com");
        let failing = Scripted::new(404, "{}");
        let http: Arc<dyn HttpClient> = failing.clone();
        let (sheet, cx) = cx.add_window_view(|window, cx| {
            ReleaseSheet::edit(
                draft_release(),
                Ok(target),
                repository,
                &accounts,
                http,
                window,
                cx,
            )
        });
        sheet.update_in(cx, ReleaseSheet::generate_notes);
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, cx| {
            assert!(sheet.notes(cx).contains("- Add export ("));
            let notice = sheet.notice().unwrap();
            assert!(
                notice.starts_with("GitHub could not write notes"),
                "{notice}"
            );
        });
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
