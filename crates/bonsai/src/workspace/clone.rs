//! The Clone Repository dialog: a URL, a destination, progress and cancel.
//! A typed URL is checked with `git ls-remote`, which works with any Git
//! server, to show whether it's reachable and offer its branches and tags.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use bonsai_git::{
    CLONE_BUNDLE_URI_SINCE, CancelToken, CloneOptions, CloneProgress, Error, Git, RemoteRefs,
    Repository, clone_name, is_empty_or_missing,
};
use futures::{StreamExt as _, channel::mpsc};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    button::{Button, ButtonSize, ButtonVariant},
    checkbox::Checkbox,
    combobox::combobox,
    dialog::{dialog_description, dialog_footer, dialog_title},
    input::{Input, InputEvent, InputState},
    progress::Progress,
    select::{SelectItem, SelectState},
    theme::UiTheme,
    tooltip::text_tooltip,
};

/// How long the URL must stay unchanged before it's checked.
const CHECK_DELAY: Duration = Duration::from_millis(500);

/// What the dialog tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloneEvent {
    /// The clone finished at this path; open it.
    Cloned(PathBuf),
    /// The user chose another destination folder; remember it.
    ParentChanged(PathBuf),
    /// The user dismissed the dialog.
    Dismissed,
    /// The clone was to start from a bundle Git couldn't read, so it
    /// downloaded everything. Comes before [`Self::Cloned`].
    BundleUnused,
}

enum Phase {
    Editing,
    Running {
        progress: Option<CloneProgress>,
        cancel: CancelToken,
    },
    Failed(SharedString),
}

/// What checking the typed URL found.
enum Check {
    /// No URL, or not checked yet.
    Idle,
    Checking,
    Found(RemoteRefs),
    /// Why the URL couldn't be checked, and whether that's because nothing
    /// is there, which a clone can't fix, rather than, say, the network.
    Failed {
        message: SharedString,
        missing: bool,
    },
}

enum Message {
    Progress(CloneProgress),
    /// Where, and whether a bundle to start from went unused.
    Done(Result<(PathBuf, bool), String>),
}

pub struct CloneDialog {
    git: Git,
    url: Entity<InputState>,
    name: Entity<InputState>,
    parent: PathBuf,
    /// Set once the user types a name, so the URL stops overwriting it.
    name_edited: bool,
    options: CloneOptions,
    /// Why the bundle last picked to start from can't be used.
    start_problem: Option<SharedString>,
    phase: Phase,
    check: Check,
    /// Stops the running `ls-remote` when the URL changes.
    check_cancel: Option<CancelToken>,
    check_task: Option<Task<()>>,
    /// The branch or tag to check out, offered once the URL is checked.
    branch: Entity<SelectState>,
    /// Repositories on this Mac Bonsai knows, to copy objects from.
    known: Vec<KnownRepository>,
    /// One of them that clones the URL, as shown and as Git is given it
    /// (its Git folder: a linked worktree can't be a reference), and
    /// whether to copy from it.
    local_copy: Option<(PathBuf, PathBuf)>,
    reuse_local: bool,
    known_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for CloneDialog {
    fn drop(&mut self) {
        if let Some(cancel) = &self.check_cancel {
            cancel.cancel();
        }
    }
}

impl EventEmitter<CloneEvent> for CloneDialog {}

impl CloneDialog {
    pub fn new(git: Git, parent: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://github.com/owner/repository.git")
        });
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("repository"));
        let subscriptions = vec![
            cx.subscribe_in(&url, window, |this, url, event, window, cx| match event {
                InputEvent::Change => {
                    if !this.name_edited
                        && let Some(derived) = clone_name(&url.read(cx).value())
                    {
                        this.name
                            .update(cx, |name, cx| name.set_value(derived, window, cx));
                    }
                    this.clear_failure();
                    this.check_later(window, cx);
                    this.find_local_copy(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.start(cx),
                _ => {}
            }),
            cx.subscribe_in(&name, window, |this, _, event, _, cx| match event {
                InputEvent::Change => {
                    this.name_edited = true;
                    this.clear_failure();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.start(cx),
                _ => {}
            }),
        ];
        url.update(cx, |url, cx| url.focus(window, cx));
        let branch = cx.new(|cx| SelectState::new([], window, cx));
        Self {
            git,
            url,
            name,
            parent,
            name_edited: false,
            options: CloneOptions::default(),
            start_problem: None,
            phase: Phase::Editing,
            check: Check::Idle,
            check_cancel: None,
            check_task: None,
            branch,
            known: Vec::new(),
            local_copy: None,
            reuse_local: true,
            known_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// The repositories on this Mac to look in for a copy of the one
    /// being cloned. Their remotes are read once, off the main thread, so
    /// typing a URL only looks them up.
    pub fn set_known_repositories(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.known = Vec::new();
        self.find_local_copy(cx);
        if paths.is_empty() {
            self.known_task = None;
            return;
        }
        let git = self.git.clone();
        let task = cx.background_spawn(async move { index_known(&git, paths) });
        self.known_task = Some(cx.spawn(async move |this, cx| {
            let known = task.await;
            let _ = this.update(cx, |this, cx| {
                this.known = known;
                this.find_local_copy(cx);
            });
        }));
    }

    /// The local repository objects will be copied from, if any.
    #[must_use]
    pub fn local_copy(&self) -> Option<&Path> {
        self.local_copy.as_ref().map(|(shown, _)| shown.as_path())
    }

    /// Looks for a known repository whose remote is the URL being cloned.
    fn find_local_copy(&mut self, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().trim().to_owned();
        let found = if url.is_empty() || self.known.is_empty() {
            None
        } else {
            remote_key(&url, None).and_then(|wanted| {
                self.known
                    .iter()
                    .find(|known| known.keys.contains(&wanted))
                    .map(|known| (known.root.clone(), known.common.clone()))
            })
        };
        if found != self.local_copy {
            // A different repository: ask afresh rather than carry over an
            // unticked box.
            self.reuse_local = true;
            self.local_copy = found;
            cx.notify();
        }
    }

    /// Puts the cursor in the URL field, or the name when a URL is set.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let field = if self.url.read(cx).value().is_empty() {
            &self.url
        } else {
            &self.name
        };
        field.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Sets the URL, as a paste or a provider's repository browser would.
    pub fn set_url(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.url
            .update(cx, |input, cx| input.set_value(url.to_owned(), window, cx));
        if !self.name_edited
            && let Some(derived) = clone_name(url)
        {
            self.name
                .update(cx, |name, cx| name.set_value(derived, window, cx));
        }
        self.check_later(window, cx);
        self.find_local_copy(cx);
        cx.notify();
    }

    /// Checks the URL with `git ls-remote` once it stops changing, stopping
    /// any check of an earlier URL.
    fn check_later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cancel) = self.check_cancel.take() {
            cancel.cancel();
        }
        self.check = Check::Idle;
        let url = self.url.read(cx).value().trim().to_owned();
        if url.is_empty() {
            self.check_task = None;
            return;
        }
        let cancel = CancelToken::new();
        self.check_cancel = Some(cancel.clone());
        let git = self.git.clone();
        self.check_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            if cancel.is_cancelled() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.check = Check::Checking;
                cx.notify();
            });
            let result = cx
                .background_spawn({
                    let cancel = cancel.clone();
                    let url = url.clone();
                    // Reading a failure looks at the disk for a local path,
                    // so it happens here too.
                    async move {
                        RemoteRefs::list(&git, &url, Some(cancel))
                            .map_err(|error| check_failure(&url, &error))
                    }
                })
                .await;
            if cancel.is_cancelled() {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.check = match result {
                    Ok(refs) => {
                        this.offer_branches(&refs, window, cx);
                        Check::Found(refs)
                    }
                    Err((message, missing)) => Check::Failed {
                        message: message.into(),
                        missing,
                    },
                };
                cx.notify();
            });
        }));
    }

    /// Checks the URL again if nothing was found there, as an account
    /// added or signed in again may see a private repository.
    pub fn recheck_not_found(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.check, Check::Failed { missing: true, .. }) && !self.is_running() {
            self.check_later(window, cx);
            cx.notify();
        }
    }

    /// Lists the checked URL's default branch, its other branches, then its
    /// tags, with the default branch chosen.
    fn offer_branches(&mut self, refs: &RemoteRefs, window: &mut Window, cx: &mut Context<Self>) {
        let mut branches: Vec<&String> = refs.branches.iter().collect();
        branches.sort_by_key(|branch| refs.default_branch.as_ref() != Some(*branch));
        let branches = branches.into_iter().map(|branch| {
            let label = if refs.default_branch.as_ref() == Some(branch) {
                format!("{branch} (default)")
            } else {
                branch.clone()
            };
            SelectItem::new(branch.clone(), label)
        });
        // `--branch` prefers a branch over a tag with the same name.
        let tags = refs
            .tags
            .iter()
            .filter(|tag| !refs.branches.contains(tag))
            .map(|tag| SelectItem::new(tag.clone(), format!("{tag} (tag)")));
        let items: Vec<_> = branches.chain(tags).collect();
        // With no default branch reported (a detached `HEAD`), nothing is
        // chosen, and the clone checks out what the remote's `HEAD` is.
        let chosen = refs.default_branch.clone().map(SharedString::from);
        self.branch.update(cx, |state, cx| {
            state.set_items(items, cx);
            state.set_value(chosen, window, cx);
        });
    }

    /// The checked URL's branches and tags, once found.
    #[must_use]
    pub fn remote_refs(&self) -> Option<&RemoteRefs> {
        match &self.check {
            Check::Found(refs) => Some(refs),
            _ => None,
        }
    }

    /// Why the URL couldn't be checked, if it couldn't.
    #[must_use]
    pub fn check_error(&self) -> Option<&SharedString> {
        match &self.check {
            Check::Failed { message, .. } => Some(message),
            _ => None,
        }
    }

    /// Chooses the branch or tag to check out, as the picker does.
    pub fn choose_branch(&mut self, branch: &str, window: &mut Window, cx: &mut Context<Self>) {
        let branch = SharedString::from(branch.to_owned());
        self.branch
            .update(cx, |state, cx| state.set_value(Some(branch), window, cx));
    }

    /// The branch or tag to pass to `--branch`: none for a default branch
    /// the remote's `HEAD` names, so the clone checks out what's shown.
    fn chosen_branch(&self, cx: &gpui_kit::App) -> Option<String> {
        let Check::Found(refs) = &self.check else {
            return None;
        };
        let chosen = self.branch.read(cx).value()?;
        refs.branch_to_clone(Some(chosen.as_ref()))
    }

    /// Why Clone can't start yet even with a valid form: the URL is still
    /// being checked, or nothing is there. A failure for another reason,
    /// such as the network, leaves Clone to try anyway.
    fn check_blocker(&self, cx: &gpui_kit::App) -> Option<&'static str> {
        if self.url.read(cx).value().trim().is_empty() {
            return None;
        }
        match &self.check {
            Check::Idle | Check::Checking => Some("Checking the repository…"),
            Check::Failed { missing: true, .. } => Some("Enter a repository URL Bonsai can reach"),
            Check::Found(_) | Check::Failed { .. } => None,
        }
    }

    /// Whether a branch or tag is chosen, which "This branch only" needs.
    fn branch_chosen(&self, cx: &gpui_kit::App) -> bool {
        matches!(self.check, Check::Found(_)) && self.branch.read(cx).value().is_some()
    }

    /// Clone only recent history, and whether to bring submodules.
    pub fn set_options(&mut self, options: CloneOptions, cx: &mut Context<Self>) {
        self.options = options;
        cx.notify();
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running { .. })
    }

    /// Where the clone would go, or why it cannot start.
    pub fn destination(&self, cx: &gpui_kit::App) -> Result<PathBuf, &'static str> {
        let url = self.url.read(cx).value();
        if url.trim().is_empty() {
            return Err("Enter the repository's URL.");
        }
        let name = self.name.read(cx).value();
        let name = name.trim();
        if name.is_empty() || name.contains('/') || name == "." || name == ".." {
            return Err("Enter a folder name.");
        }
        let destination = self.parent.join(name);
        if !is_empty_or_missing(&destination) {
            return Err("A folder with this name already exists there.");
        }
        Ok(destination)
    }

    fn clear_failure(&mut self) {
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Editing;
        }
    }

    /// Starts the clone when the form is valid.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        let Ok(destination) = self.destination(cx) else {
            return;
        };
        // Not while the URL is being checked or nothing is there. A clone
        // asked for before the check begins goes ahead, as Git would.
        if !matches!(self.check, Check::Idle) && self.check_blocker(cx).is_some() {
            return;
        }
        let url = self.url.read(cx).value().trim().to_owned();
        let cancel = CancelToken::new();
        self.phase = Phase::Running {
            progress: None,
            cancel: cancel.clone(),
        };
        cx.notify();

        let (sender, mut receiver) = mpsc::unbounded();
        let git = self.git.clone();
        let options = CloneOptions {
            branch: self.chosen_branch(cx),
            single_branch: self.options.single_branch && self.branch_chosen(cx),
            start_from: self.start_from(cx),
            reuse_from: self
                .local_copy
                .clone()
                .filter(|_| self.reuse_local && !self.options.files_on_demand)
                .map(|(_, reference)| reference),
            ..self.options.clone()
        };
        let from_bundle = options.start_from.is_some();
        cx.background_spawn(async move {
            let progress = sender.clone();
            let result = Repository::clone_with(
                &git,
                &url,
                &destination,
                options,
                move |update| {
                    let _ = progress.unbounded_send(Message::Progress(update));
                },
                Some(cancel),
            )
            .map(|repository| {
                let unused = from_bundle && !repository.forget_clone_bundle();
                (repository.root().to_path_buf(), unused)
            })
            .map_err(|error| error.to_string());
            let _ = sender.unbounded_send(Message::Done(result));
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Some(message) = receiver.next().await {
                let Ok(()) = this.update(cx, |this, cx| this.receive(message, cx)) else {
                    return;
                };
            }
        })
        .detach();
    }

    fn receive(&mut self, message: Message, cx: &mut Context<Self>) {
        match message {
            Message::Progress(update) => {
                if let Phase::Running { progress, .. } = &mut self.phase {
                    *progress = Some(update);
                }
            }
            Message::Done(Ok((path, bundle_unused))) => {
                self.phase = Phase::Editing;
                if bundle_unused {
                    cx.emit(CloneEvent::BundleUnused);
                }
                cx.emit(CloneEvent::Cloned(path));
            }
            Message::Done(Err(error)) => {
                // A cancelled clone goes back to the form quietly.
                self.phase = if matches!(self.phase, Phase::Running { ref cancel, .. } if cancel.is_cancelled())
                {
                    Phase::Editing
                } else {
                    Phase::Failed(error.into())
                };
            }
        }
        cx.notify();
    }

    /// Stops a running clone; its partial folder is removed.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Phase::Running { cancel, .. } = &self.phase {
            cancel.cancel();
        }
        cx.notify();
    }

    /// Picks a `.bundle` file to clone from, such as one saved with Save as
    /// Bundle.
    fn choose_bundle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Clone".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(bundle) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.clear_failure();
                this.set_url(&bundle.to_string_lossy(), window, cx);
            });
        })
        .detach();
    }

    /// Whether this Git can start a clone from a bundle, and the URL isn't
    /// a bundle itself.
    fn can_start_from_bundle(&self, cx: &gpui_kit::App) -> bool {
        self.git.version() >= CLONE_BUNDLE_URI_SINCE
            && !Path::new(self.url.read(cx).value().trim()).is_file()
    }

    /// The bundle to start from, when it applies.
    fn start_from(&self, cx: &gpui_kit::App) -> Option<String> {
        self.can_start_from_bundle(cx)
            .then(|| self.options.start_from.clone())
            .flatten()
    }

    /// Picks a `.bundle` file to read history from before downloading the
    /// rest; cancelling leaves the option off.
    fn choose_start_bundle(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Start from Bundle".into()),
        });
        cx.spawn(async move |this, cx| {
            let chosen = match paths.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            // Git would quietly download everything from a bundle it can't
            // start from: say why now instead.
            let problem = match chosen.clone() {
                Some(path) => {
                    cx.background_spawn(async move { bonsai_git::bundle_start_problem(&path) })
                        .await
                }
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                this.start_problem = problem.map(SharedString::from);
                this.options.start_from = chosen
                    .filter(|_| problem.is_none())
                    .map(|path| path.to_string_lossy().into_owned());
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_parent(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(parent) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.parent.clone_from(&parent);
                this.clear_failure();
                cx.emit(CloneEvent::ParentChanged(parent));
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for CloneDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let running = self.is_running();
        let validity = self.destination(cx);
        let blocker = self.check_blocker(cx);
        let branch_chosen = self.branch_chosen(cx);
        let can_start_from_bundle = self.can_start_from_bundle(cx);
        let start_from = self.start_from(cx);
        let has_refs = matches!(&self.check, Check::Found(refs) if !refs.branches.is_empty() || !refs.tags.is_empty());
        let field_label = |text: &'static str| {
            div()
                .text_sm()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(text)
        };
        let status = match &self.phase {
            Phase::Running { progress, .. } => {
                let (value, label) =
                    progress
                        .as_ref()
                        .map_or((0., "Connecting…".to_owned()), |p| {
                            let label = match (p.done, p.total) {
                                (Some(done), Some(total)) => {
                                    format!("{} {done} of {total}", p.phase)
                                }
                                _ => p.phase.clone(),
                            };
                            (f64::from(p.overall().unwrap_or(0.)) * 100., label)
                        });
                Some(
                    Progress::new("clone.progress")
                        .value(value)
                        .label(label)
                        .into_any_element(),
                )
            }
            Phase::Failed(error) => Some(
                div()
                    .id("clone.error")
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .text_sm()
                    .text_color(c.destructive)
                    .child(error.clone())
                    .into_any_element(),
            ),
            Phase::Editing => None,
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("clone.title", cx).child("Clone Repository"))
            .child(dialog_description("clone.description", cx).child(
                "Any HTTPS or SSH URL works, from GitHub, GitLab, Bitbucket, Codeberg or your own server, and so does a .bundle file.",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(field_label("URL or bundle file"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.url).aria_label("Repository URL")),
                            )
                            .child(
                                Button::new("clone.bundle")
                                    .variant(ButtonVariant::Outline)
                                    .label("Choose Bundle…")
                                    .disabled(running)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_bundle(window, cx);
                                    })),
                            ),
                    )
                    .when_some(self.check_status(&theme), gpui_kit::ParentElement::child),
            )
            // Always there, so the sheet keeps its height as the URL is
            // checked; it opens once there's something to choose.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(field_label("Branch or tag"))
                    .child(
                        combobox(&self.branch)
                            .aria_label("Branch or tag to check out")
                            .placeholder(match &self.check {
                                Check::Found(_) if has_refs => "Search branches and tags…",
                                Check::Found(_) => "The repository has no branches yet",
                                _ => "Enter a URL to choose a branch",
                            })
                            .disabled(running || !has_refs),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(field_label("Clone into"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color(c.muted_foreground)
                                    .child(self.parent.to_string_lossy().into_owned()),
                            )
                            .child(
                                Button::new("clone.choose")
                                    .variant(ButtonVariant::Outline)
                                    .label("Choose…")
                                    .disabled(running)
                                    .on_click(cx.listener(|this, _, _, cx| this.choose_parent(cx))),
                            ),
                    )
                    .child(Input::new(&self.name).aria_label("Folder name")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .text_sm()
                    .child(option_row(
                        Checkbox::new("clone.shallow")
                            .checked(self.options.shallow && start_from.is_none())
                            .disabled(running || start_from.is_some())
                            .aria_label("Recent history only")
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.options.shallow = *checked;
                                cx.notify();
                            })),
                        "Recent history only",
                        "Faster for big repositories. History can fetch the rest later.",
                        c.muted_foreground,
                    ))
                    .child(option_row(
                        // Means nothing until there's a branch to keep.
                        Checkbox::new("clone.single-branch")
                            .checked(self.options.single_branch && branch_chosen)
                            .disabled(running || !branch_chosen)
                            .aria_label("This branch only")
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.options.single_branch = *checked;
                                cx.notify();
                            })),
                        "This branch only",
                        "Skips the other branches, for a smaller clone.",
                        c.muted_foreground,
                    )
                    .when(!branch_chosen, |row| row.text_color(c.muted_foreground)))
                    .child(option_row(
                        Checkbox::new("clone.files-on-demand")
                            .checked(self.options.files_on_demand)
                            .disabled(running)
                            .aria_label("Download file contents as needed")
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.options.files_on_demand = *checked;
                                cx.notify();
                            })),
                        "Download file contents as needed",
                        "All history, with older versions of files downloaded when you open them.",
                        c.muted_foreground,
                    ))
                    .when_some(
                        self.local_copy.clone().filter(|_| !self.options.files_on_demand),
                        |column, (local, _)| {
                        let name = local.file_name().map_or_else(
                            || local.display().to_string(),
                            |name| name.to_string_lossy().into_owned(),
                        );
                        column.child(option_row(
                            Checkbox::new("clone.reuse-local")
                                .checked(self.reuse_local)
                                .disabled(running)
                                .aria_label("Copy from the clone on this Mac")
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.reuse_local = *checked;
                                    cx.notify();
                                })),
                            "Copy from the clone on this Mac",
                            format!(
                                "Copies what it can from {name} ({}) instead of downloading it. The new clone doesn't depend on it afterwards.",
                                super::only_here::home_relative(&local)
                            ),
                            c.muted_foreground,
                        ))
                    })
                    .child(option_row(
                        Checkbox::new("clone.submodules")
                            .checked(self.options.submodules)
                            .disabled(running)
                            .aria_label("Include submodules")
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.options.submodules = *checked;
                                cx.notify();
                            })),
                        "Include submodules",
                        "Clones the repositories this one depends on, too.",
                        c.muted_foreground,
                    ))
                    .child(
                        option_row(
                            Checkbox::new("clone.start-from-bundle")
                                .checked(start_from.is_some())
                                .disabled(running || !can_start_from_bundle)
                                .aria_label("Start from a bundle file")
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    if *checked {
                                        this.choose_start_bundle(cx);
                                    } else {
                                        this.options.start_from = None;
                                        this.start_problem = None;
                                        cx.notify();
                                    }
                                })),
                            "Start from a bundle file",
                            match (&start_from, can_start_from_bundle) {
                                (None, true) if self.start_problem.is_some() => {
                                    self.start_problem.clone().unwrap_or_default().to_string()
                                }
                                (Some(bundle), _) => format!(
                                    "Reads history from {} first, then downloads only what's newer.",
                                    Path::new(bundle).file_name().map_or_else(
                                        || bundle.clone(),
                                        |name| name.to_string_lossy().into_owned()
                                    )
                                ),
                                (None, true) => "For a big repository on a slow connection: reads history from a .bundle file first, then downloads only what's newer.".to_owned(),
                                (None, false) if self.git.version() < CLONE_BUNDLE_URI_SINCE => format!(
                                    "Needs Git {CLONE_BUNDLE_URI_SINCE} or later."
                                ),
                                (None, false) => "Cloning from a bundle file already.".to_owned(),
                            },
                            if can_start_from_bundle && start_from.is_none() && self.start_problem.is_some() {
                                c.destructive
                            } else {
                                c.muted_foreground
                            },
                        )
                        .when(!can_start_from_bundle, |row| row.text_color(c.muted_foreground)),
                    ),
            )
            .when_some(status, gpui_kit::ParentElement::child)
            .when(!running, |this| {
                this.when_some(
                    validity
                        .as_ref()
                        .err()
                        .filter(|_| !self.url.read(cx).value().is_empty()),
                    |this, reason| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(c.muted_foreground)
                                .child(*reason),
                        )
                    },
                )
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("clone.cancel")
                            .variant(ButtonVariant::Outline)
                            .label(if running { "Stop" } else { "Cancel" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_running() {
                                    this.cancel(cx);
                                } else {
                                    cx.emit(CloneEvent::Dismissed);
                                }
                            })),
                    )
                    .child({
                        let button_theme = theme.clone();
                        // Why Clone can't start, if it can't: the form first,
                        // then the URL's check.
                        let reason = validity.as_ref().err().copied().or(blocker);
                        let inactive = !running && reason.is_some();
                        div()
                            .id("clone.start.tip")
                            .when_some(reason.filter(|_| inactive), |this, reason| {
                                this.tooltip(move |_, cx| text_tooltip(reason.into(), cx))
                            })
                            .child(
                                Button::new("clone.start")
                                    .label(if running { "Cloning…" } else { "Clone" })
                                    .disabled(running)
                                    .when(inactive, |button| {
                                        button.style_with(move |button| {
                                            crate::ui::inactive_primary(
                                                button,
                                                ButtonSize::Default,
                                                &button_theme,
                                            )
                                        })
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                            )
                    }),
            )
    }
}

impl CloneDialog {
    /// The line under the URL: checking, what was found, or why it failed.
    fn check_status(&self, theme: &UiTheme) -> Option<gpui_kit::AnyElement> {
        let c = &theme.colors;
        let (icon, color, text): (LucideIcon, gpui_kit::Rgba, SharedString) = match &self.check {
            Check::Idle => return None,
            Check::Checking => (
                LucideIcon::LoaderCircle,
                c.muted_foreground,
                "Checking the repository…".into(),
            ),
            Check::Found(refs) => (
                LucideIcon::CircleCheck,
                c.success,
                found_summary(refs).into(),
            ),
            Check::Failed { message, .. } => {
                (LucideIcon::CircleAlert, c.destructive, message.clone())
            }
        };
        Some(
            div()
                .id("clone.check")
                .flex()
                .items_start()
                .gap(px(6.))
                .text_xs()
                .text_color(if matches!(self.check, Check::Failed { .. }) {
                    c.destructive
                } else {
                    c.muted_foreground
                })
                .child(
                    div()
                        .pt(px(1.))
                        .child(lucide(icon).size(px(13.)).text_color(color)),
                )
                .child(div().flex_1().min_w_0().child(text))
                .into_any_element(),
        )
    }
}

/// "Found. Default branch main · 4 branches, 2 tags."
fn found_summary(refs: &RemoteRefs) -> String {
    if refs.branches.is_empty() && refs.tags.is_empty() {
        return "Found. The repository is empty.".to_owned();
    }
    let count =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut counts = count(refs.branches.len(), "branch", "branches");
    if !refs.tags.is_empty() {
        counts = format!("{counts}, {}", count(refs.tags.len(), "tag", "tags"));
    }
    match &refs.default_branch {
        Some(branch) => format!("Found. Default branch {branch} · {counts}."),
        None => format!("Found. {counts}."),
    }
}

/// One sentence on why `url` couldn't be checked, Git's own message when the
/// cause isn't recognized, and whether nothing is there: a local path that
/// doesn't exist or holds no repository or bundle, or a server's "not
/// found". A timeout or Git failing to run says so without blocking Clone.
fn check_failure(url: &str, error: &Error) -> (String, bool) {
    if let Some(path) = local_path(url)
        && matches!(error, Error::Failed { .. })
        && !holds_repository(&path)
    {
        return ("No repository at that path.".to_owned(), true);
    }
    if let Some(failure) = error.remote_failure() {
        return (
            failure.message().to_owned(),
            failure == bonsai_git::RemoteFailure::NotFound,
        );
    }
    let message = match error {
        Error::TimedOut(_) => format!(
            "The server didn't answer within {} seconds. Check the URL and your connection.",
            RemoteRefs::TIMEOUT.as_secs()
        ),
        Error::Failed { record } => record
            .stderr
            .lines()
            .map(|line| {
                let line = line.trim();
                line.strip_prefix("fatal: ")
                    .or_else(|| line.strip_prefix("error: "))
                    .unwrap_or(line)
            })
            .find(|line| !line.is_empty())
            .map_or_else(|| error.to_string(), str::to_owned),
        _ => error.to_string(),
    };
    (message, false)
}

/// The path on this computer `url` names (a folder or a bundle file), or
/// `None` for a server. A URL with a scheme other than `file://` is a
/// server even when it ends in `.bundle`; so is `host:path`.
fn local_path(url: &str) -> Option<PathBuf> {
    if let Some(path) = url.strip_prefix("file://") {
        return Some(PathBuf::from(path));
    }
    if let Some(rest) = url.strip_prefix("~/") {
        return std::env::var_os("HOME").map(|home| PathBuf::from(home).join(rest));
    }
    let windows_drive = url.as_bytes().get(1..3) == Some(b":\\");
    let scheme_or_host = !windows_drive
        && url
            .split('/')
            .next()
            .is_some_and(|first| first.contains(':'));
    (!scheme_or_host
        && (url.starts_with('/')
            || url.starts_with("./")
            || url.starts_with("../")
            || windows_drive
            || url.ends_with(".bundle")))
    .then(|| PathBuf::from(url))
}

/// Whether `path` could hold something to clone: a file (a bundle) or a
/// folder with a repository in it. When it does, a failure to list it is
/// worth showing in Git's words rather than as "nothing there".
fn holds_repository(path: &Path) -> bool {
    path.is_file()
        || path.join(".git").exists()
        || (path.join("HEAD").is_file() && path.join("objects").is_dir())
}

/// A repository on this Mac that a clone could copy objects from.
struct KnownRepository {
    root: PathBuf,
    /// Its Git folder, shared by its linked worktrees.
    common: PathBuf,
    /// [`remote_key`] of each of its remotes.
    keys: Vec<String>,
}

/// Reads the remotes of each repository, leaving out ones Git can't
/// borrow from: a shallow clone (Git skips it) and a partial clone (it
/// lacks files its history names, which the server then wouldn't send).
fn index_known(git: &Git, paths: Vec<PathBuf>) -> Vec<KnownRepository> {
    let mut known = Vec::new();
    for root in paths {
        if known.iter().any(|k: &KnownRepository| k.root == root) || !root.is_dir() {
            continue;
        }
        let Ok(output) = git.run_unchecked(
            &git.command([
                "config",
                "--get-regexp",
                r"^(remote\..*\.(url|promisor)|extensions\.partialclone)$",
            ])
            .cwd(&root),
        ) else {
            continue;
        };
        let text = output.stdout_lossy();
        let mut keys = Vec::new();
        let mut partial = false;
        for line in text.lines() {
            // A setting with no value is printed without one: true.
            let (name, value) = line.split_once(' ').unwrap_or((line, "true"));
            // Git prints these names in lower case.
            let setting = name.rsplit('.').next().unwrap_or_default();
            if name == "extensions.partialclone" || (setting == "promisor" && is_true(value)) {
                partial = true;
            } else if setting == "url"
                && let Some(key) = remote_key(value, Some(&root))
            {
                keys.push(key);
            }
        }
        if partial || keys.is_empty() {
            continue;
        }
        let Ok(common) = git.run(
            &git.command(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .cwd(&root),
        ) else {
            continue;
        };
        let common = PathBuf::from(common.stdout_lossy().trim());
        if common.join("shallow").exists() {
            continue;
        }
        known.push(KnownRepository { root, common, keys });
    }
    known
}

/// Whether a Git setting's value means yes.
fn is_true(value: &str) -> bool {
    ["true", "yes", "on", "1"]
        .iter()
        .any(|word| value.trim().eq_ignore_ascii_case(word))
}

/// What a remote URL is compared by: a hosted repository's host and
/// path, however it's spelled, or a repository on disk by its real path
/// (`relative_to` resolves a remote's relative path).
fn remote_key(url: &str, relative_to: Option<&Path>) -> Option<String> {
    let url = url.trim();
    if let Some(key) = crate::remote_browser::repository_key(url) {
        return Some(key);
    }
    let path = url.strip_prefix("file://").unwrap_or(url);
    if path.is_empty() || path.contains("::") {
        return None;
    }
    let path = Path::new(path);
    let path = match relative_to {
        Some(base) if path.is_relative() => base.join(path),
        _ => path.to_path_buf(),
    };
    let real = path.canonicalize().ok()?;
    // `x` and `x/.git` are the same repository.
    let real = if real.file_name().is_some_and(|name| name == ".git") {
        real.parent().map(Path::to_path_buf).unwrap_or(real)
    } else {
        real
    };
    Some(format!("file:{}", real.display()))
}

/// A checkbox with a label and a quieter line explaining it.
fn option_row(
    checkbox: Checkbox,
    label: &'static str,
    detail: impl Into<SharedString>,
    muted: gpui_kit::Rgba,
) -> gpui_kit::Div {
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .child(div().pt(px(2.)).child(checkbox))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(label)
                .child(div().text_xs().text_color(muted).child(detail.into())),
        )
}

#[cfg(test)]
mod check_tests {
    use std::time::{Duration, SystemTime};

    use bonsai_git::CommandRecord;

    use super::*;

    fn failed(stderr: &str) -> Error {
        Error::Failed {
            record: Box::new(CommandRecord {
                args: Vec::new(),
                cwd: None,
                started_at: SystemTime::now(),
                duration: Duration::ZERO,
                exit_code: Some(128),
                stdout: String::new(),
                stderr: stderr.to_owned(),
                cancelled: false,
            }),
        }
    }

    #[test]
    fn only_local_paths_are_checked_on_disk() {
        assert_eq!(
            local_path("file:///tmp/x").as_deref(),
            Some(Path::new("/tmp/x"))
        );
        assert!(local_path("/tmp/x.bundle").is_some());
        assert!(local_path("../x").is_some());
        assert!(local_path("x.bundle").is_some());
        assert!(local_path("C:\\work\\x").is_some());
        assert_eq!(local_path("https://example.com/x.bundle"), None);
        assert_eq!(local_path("git@host:team/x.bundle"), None);
        assert_eq!(local_path("ssh://host/x.git"), None);
        assert_eq!(local_path("https://github.com/a/b.git"), None);
    }

    #[test]
    fn only_a_missing_local_repository_blocks_clone() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing").display().to_string();
        let error = failed("fatal: '/x' does not appear to be a git repository");
        assert_eq!(
            check_failure(&missing, &error),
            ("No repository at that path.".to_owned(), true)
        );
        // An empty folder holds no repository either.
        let empty = dir.path().display().to_string();
        assert!(check_failure(&empty, &error).1);
        // A repository that fails for another reason shows Git's message.
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let (message, missing_repo) =
            check_failure(&empty, &failed("fatal: detected dubious ownership"));
        assert_eq!(message, "detected dubious ownership");
        assert!(!missing_repo);
        // A timeout or no Git at all doesn't block.
        assert!(!check_failure(&missing, &Error::TimedOut(Duration::from_secs(15))).1);
        assert!(!check_failure(&missing, &Error::GitNotFound).1);
        // A bundle URL on a server is the server's failure, not a path's.
        let (message, missing_repo) = check_failure(
            "https://example.com/x.bundle",
            &failed(
                "fatal: unable to access 'https://example.com/x.bundle/': Could not resolve host: example.com",
            ),
        );
        assert_ne!(message, "No repository at that path.");
        assert!(!missing_repo);
    }
}
