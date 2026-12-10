//! The Inbox view: the account's unread notifications for the hosted
//! repository (to-dos on GitLab), with buttons to open each one in Bonsai
//! or a browser and to mark it read; or, scoped Everywhere, every connected
//! account's notifications in every repository ([`GlobalInboxView`]).

use std::time::{Duration, Instant};

use crate::list_keys::{ListKeys, ListMove};
use bonsai_providers::{Notification, NotificationSubject};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    global_inbox::GlobalInbox,
    global_inbox_view::GlobalInboxView,
    hosted::{HostedEnv, read_account, read_session},
    inbox_reads::InboxReads,
    releases_view::when,
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

/// How long a read stays fresh before the next change reads it again.
const STALE: Duration = Duration::from_mins(5);

/// How long after a read showing the Inbox reads it again: the age at
/// which Pull Requests reads its list again, too.
const SHOWN_STALE: Duration = Duration::from_mins(1);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Loading,
    Ready,
    /// Why the inbox can't be shown here.
    Unavailable(SharedString),
    Failed(SharedString),
}

/// Which notifications the Inbox lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InboxScope {
    /// The open repository's.
    #[default]
    Repository,
    /// Every connected account's, in every repository.
    Everywhere,
}

/// What the Inbox asks the workspace to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboxEvent {
    /// Show this pull request in Pull Requests.
    OpenPull(u64),
    /// Show this issue in Issues.
    OpenIssue(u64),
}

pub struct InboxView {
    model: Entity<RepositoryModel>,
    env: Option<HostedEnv>,
    notifications: Vec<Notification>,
    status: Status,
    /// The selected notification, by its id.
    selected: Option<String>,
    /// The keyboard in the list of notifications.
    list_keys: ListKeys,
    /// Ids being marked read.
    marking: Vec<String>,
    /// The notifications marked read here, by id and when each was last
    /// updated: they stay off the list while the host still lists them
    /// unchanged, as a read asked before they were marked does, or a host
    /// slow to catch up.
    dismissed: std::collections::HashSet<(String, String)>,
    notice: Option<(bool, SharedString)>,
    /// Why the notifications shown couldn't be read again, when they
    /// couldn't: they stay, as they were last read.
    stale: Option<SharedString>,
    /// When the list was last read, to read it again when stale.
    read_at: Option<Instant>,
    /// Which account read the list, and for which repository (`host/user`
    /// and `owner/name`), so a read for another one isn't taken as fresh.
    read_for: Option<(String, String)>,
    task: Option<Task<()>>,
    mark_tasks: Vec<Task<()>>,
    scope: InboxScope,
    /// The Everywhere list, when the app reads every account's inbox.
    everywhere: Option<(Entity<GlobalInboxView>, Subscription)>,
    _events: Subscription,
}

impl EventEmitter<InboxEvent> for InboxView {}

impl InboxView {
    #[must_use]
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        // Kept current in the background, so the sidebar can count unread
        // notifications: after a fetch, and when a read is stale.
        let events = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            let force = matches!(
                event,
                RepositoryEvent::OperationFinished { name, error: None, .. }
                    if name.starts_with("Fetch") || name.starts_with("Pull")
            );
            this.refresh(force, cx);
        });
        Self {
            model,
            env: None,
            notifications: Vec::new(),
            status: Status::Loading,
            selected: None,
            list_keys: ListKeys::default(),
            dismissed: std::collections::HashSet::new(),
            stale: None,
            marking: Vec::new(),
            notice: None,
            read_at: None,
            read_for: None,
            task: None,
            mark_tasks: Vec::new(),
            scope: InboxScope::default(),
            everywhere: None,
            _events: events,
        }
    }

    pub fn set_hosted_env(&mut self, env: HostedEnv, cx: &mut Context<Self>) {
        self.env = Some(env);
        self.read_at = None;
        self.refresh(false, cx);
    }

    /// How many notifications are unread, once read.
    #[must_use]
    pub fn unread(&self) -> usize {
        self.notifications.len()
    }

    /// Lists every account's notifications with `view` when scoped
    /// Everywhere.
    pub fn set_everywhere(&mut self, view: Entity<GlobalInboxView>, cx: &mut Context<Self>) {
        let observe = cx.observe(&view, |_, _, cx| cx.notify());
        self.everywhere = Some((view, observe));
        cx.notify();
    }

    #[must_use]
    pub fn everywhere(&self) -> Option<&Entity<GlobalInboxView>> {
        self.everywhere.as_ref().map(|(view, _)| view)
    }

    /// The scope asked for. A repository with no inbox Bonsai can read
    /// shows Everywhere instead, when there is one.
    #[must_use]
    pub fn scope(&self) -> InboxScope {
        match self.status {
            Status::Unavailable(_) if self.everywhere.is_some() => InboxScope::Everywhere,
            _ => self.scope,
        }
    }

    pub fn set_scope(&mut self, scope: InboxScope, cx: &mut Context<Self>) {
        self.scope = scope;
        if scope == InboxScope::Everywhere
            && let Some(view) = self.everywhere()
        {
            let inbox = view.read(cx).inbox().clone();
            inbox.update(cx, GlobalInbox::tick);
        }
        cx.notify();
    }

    /// How many unread notifications the current scope lists.
    #[must_use]
    pub fn unread_in_scope(&self, cx: &App) -> usize {
        match (self.scope(), self.everywhere()) {
            (InboxScope::Everywhere, Some(view)) => view.read(cx).inbox().read(cx).unread(),
            _ => self.unread(),
        }
    }

    /// Reads again: the repository's list, or every account's.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        match (self.scope(), self.everywhere()) {
            (InboxScope::Everywhere, Some(view)) => {
                let inbox = view.read(cx).inbox().clone();
                inbox.update(cx, GlobalInbox::refresh);
            }
            _ => self.load(cx),
        }
    }

    /// The Inbox is shown: reads the list, unless it's being read or was
    /// read in the last minute, as it is in the background when the
    /// repository opens. Reload reads it whenever it's asked.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.activate_at(Instant::now(), cx);
    }

    /// Takes the last read as stale, so the Inbox reads its list again as
    /// it next shows: accounts may have changed.
    pub fn forget_read(&mut self) {
        self.read_at = None;
        // A read under way may be the old account's: the next one replaces
        // it.
        self.task = None;
    }

    /// The account the list is read with and the repository it's read
    /// for, as [`Self::load`] would read it now.
    fn reading_for(&self, cx: &App) -> Option<(String, String)> {
        let env = self.env.as_ref()?;
        crate::hosted::read_target(self.model.read(cx).snapshot(), env)
    }

    /// [`Self::activate`] at `now`. A list read, or being read, with
    /// another account or for another repository is read again.
    pub fn activate_at(&mut self, now: Instant, cx: &mut Context<Self>) {
        let same = self.read_for.is_some() && self.read_for == self.reading_for(cx);
        let reading = same && self.task.is_some();
        let read = same
            && self.status == Status::Ready
            // One that couldn't be read again is, as it shows.
            && self.stale.is_none()
            && self
                .read_at
                .is_some_and(|at| now.saturating_duration_since(at) < SHOWN_STALE);
        if reading || read {
            return;
        }
        self.load(cx);
    }

    /// Reads the list again when `force` is set or the last read is stale,
    /// quietly: only a host Bonsai is signed in to is asked.
    pub fn refresh(&mut self, force: bool, cx: &mut Context<Self>) {
        let fresh = self.read_at.is_some_and(|at| at.elapsed() < STALE);
        if self.task.is_some() || (fresh && !force) {
            return;
        }
        if self.env.is_none() {
            return;
        }
        // A repository with no inbox only records why, which shows
        // Everywhere in its place.
        self.load(cx);
    }

    #[must_use]
    pub fn notifications(&self) -> &[Notification] {
        &self.notifications
    }

    #[must_use]
    pub fn selected(&self) -> Option<&Notification> {
        let id = self.selected.as_deref()?;
        self.notifications.iter().find(|n| n.id == id)
    }

    /// Why the notifications shown couldn't be read again, when they
    /// couldn't.
    #[must_use]
    pub fn stale(&self) -> Option<&str> {
        self.stale.as_deref()
    }

    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|(_, text)| text.as_ref())
    }

    /// Reads the unread notifications.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        let session = self
            .env
            .as_ref()
            .and_then(|env| read_session(self.model.read(cx).snapshot(), env));
        let Some((full_name, api, provider)) = session else {
            self.task = None;
            self.read_for = None;
            self.set_unavailable(
                "Connect an account for this repository's host in Accounts to see your notifications."
                    .into(),
                cx,
            );
            return;
        };
        let account = self
            .env
            .as_ref()
            .and_then(|env| read_account(self.model.read(cx).snapshot(), env));
        let read_for = account.map(|account| (account, full_name.clone()));
        if read_for != self.read_for {
            // Another account's, or another repository's, list isn't shown
            // while this one is read.
            self.notifications.clear();
            self.dismissed.clear();
            self.stale = None;
            self.selected = None;
            self.read_for = read_for;
        }
        if !provider.can_list_notifications() {
            self.task = None;
            self.set_unavailable(
                format!(
                    "{} has no notifications Bonsai can read yet.",
                    provider.kind().name()
                )
                .into(),
                cx,
            );
            return;
        }
        if self.notifications.is_empty() {
            self.status = Status::Loading;
        }
        self.read_at = Some(Instant::now());
        // What's read is kept here when the host keeps no read state.
        let local = self.local_reads(provider.as_ref(), cx);
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = provider.notifications(&api, &full_name).await;
            let _ = this.update(cx, |this, cx| {
                this.task = None;
                match result {
                    Ok(notifications) => {
                        let mut notifications = match &local {
                            Some((account, path)) => {
                                InboxReads::load(path).unread(account, notifications)
                            }
                            None => notifications,
                        };
                        // Ones marked read here stay off the list while
                        // the host still lists them unchanged, and are
                        // forgotten once it doesn't.
                        let mut still = std::collections::HashSet::new();
                        notifications.retain(|n| {
                            let key = (n.id.clone(), n.updated_at.clone());
                            if this.dismissed.contains(&key) {
                                still.insert(key);
                                false
                            } else {
                                true
                            }
                        });
                        this.dismissed = still;
                        this.notifications = notifications;
                        this.stale = None;
                        this.status = Status::Ready;
                        if this.selected().is_none() {
                            this.selected = this.notifications.first().map(|n| n.id.clone());
                        }
                    }
                    Err(error) => {
                        let why: SharedString = error.to_string().into();
                        // The notifications shown stay when reading them
                        // again fails, and say they weren't updated.
                        // (Before, the list gave way to the error until a
                        // read worked: after any fetch, with the host in
                        // trouble for a moment.)
                        if this.status == Status::Ready && !this.notifications.is_empty() {
                            this.stale = Some(why);
                        } else {
                            this.status = Status::Failed(why);
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The account and accounts file to keep what's read in, when the host
    /// keeps no read state (Bitbucket and Azure DevOps).
    fn local_reads(
        &self,
        provider: &dyn bonsai_providers::Provider,
        cx: &App,
    ) -> Option<(String, std::path::PathBuf)> {
        if provider.keeps_read_state() {
            return None;
        }
        let env = self.env.as_ref()?;
        let account = read_account(self.model.read(cx).snapshot(), env)?;
        Some((account, env.accounts_path.clone()))
    }

    /// Records why there's no inbox here, redrawing only if that's news:
    /// it's checked again on every change to the repository.
    fn set_unavailable(&mut self, why: SharedString, cx: &mut Context<Self>) {
        let status = Status::Unavailable(why);
        if self.status != status {
            self.status = status;
            cx.notify();
        }
    }

    /// Moves the selection through the notifications as a key in the
    /// list asks, and scrolls its row into view.
    pub(crate) fn move_selection(&mut self, to: ListMove, _held: bool, cx: &mut Context<Self>) {
        let current = self
            .selected
            .as_deref()
            .and_then(|id| self.notifications.iter().position(|n| n.id == id));
        let Some(at) = to.from(current, self.notifications.len()) else {
            return;
        };
        let id = self.notifications[at].id.clone();
        self.list_keys.reveal(at);
        self.select(&id, cx);
    }

    /// Whether the keyboard is on this repository's own list, not
    /// Everywhere's, which every tab shares.
    pub(crate) fn own_list_focused(&self, window: &Window) -> bool {
        self.list_keys.is_focused(window)
    }

    /// Whether the keyboard is on the list.
    pub(crate) fn list_focused(&self, window: &Window, cx: &App) -> bool {
        self.list_keys.is_focused(window)
            || self
                .everywhere()
                .is_some_and(|view| view.read(cx).list_focused(window))
    }

    /// Gives the list of notifications the keyboard, so the arrow keys
    /// move through it.
    pub fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scope() == InboxScope::Everywhere
            && let Some(everywhere) = self.everywhere().cloned()
        {
            everywhere.update(cx, |view, cx| view.focus_list(window, cx));
        } else {
            self.list_keys.focus(window, cx);
        }
    }

    /// Keeps the keyboard on the list that draws, when the scope changes
    /// by itself: a repository's inbox found readable, or not, shows its
    /// own list or Everywhere's in place of the other. GPUI drops the
    /// app's commands while the keyboard is on something not drawn.
    fn keep_list_focus(&self, scope: InboxScope, window: &mut Window, cx: &mut Context<Self>) {
        let Some(everywhere) = self.everywhere().cloned() else {
            return;
        };
        if scope == InboxScope::Everywhere {
            // Its own pane holds Everywhere's list, whose keys it would
            // take for the repository's.
            if self.list_keys.is_focused(window) {
                everywhere.update(cx, |view, cx| view.focus_list(window, cx));
            }
        } else if everywhere.read(cx).list_focused(window) {
            self.list_keys.focus(window, cx);
        }
    }

    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(id) {
            return;
        }
        self.selected = Some(id.to_owned());
        self.notice = None;
        cx.notify();
    }

    /// Marks notifications read on the host and takes them off the list.
    pub fn mark_read(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| !self.marking.contains(id))
            .collect();
        if ids.is_empty() {
            return;
        }
        let session = self
            .env
            .as_ref()
            .and_then(|env| read_session(self.model.read(cx).snapshot(), env));
        let Some((full_name, api, provider)) = session else {
            return;
        };
        if let Some((account, path)) = self.local_reads(provider.as_ref(), cx) {
            let read: Vec<&Notification> = self
                .notifications
                .iter()
                .filter(|n| ids.contains(&n.id))
                .collect();
            InboxReads::load(&path).mark(&account, read);
            if let Some(inbox) = crate::global_inbox::get(cx) {
                inbox.update(cx, |inbox, cx| inbox.forget(&full_name, &ids, cx));
            }
            self.notice = None;
            self.finish_marking(&ids, None, cx);
            return;
        }
        self.marking.extend(ids.iter().cloned());
        self.notice = None;
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let mut done = Vec::new();
            let mut failure = None;
            for id in &ids {
                match provider.mark_notification_read(&api, id).await {
                    Ok(()) => done.push(id.clone()),
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.marking.retain(|id| !ids.contains(id));
                if let Some(inbox) = crate::global_inbox::get(cx) {
                    inbox.update(cx, |inbox, cx| inbox.forget(&full_name, &done, cx));
                }
                this.finish_marking(&done, failure, cx);
            });
        });
        self.mark_tasks.retain(|task| !task.is_ready());
        self.mark_tasks.push(task);
    }

    fn finish_marking(&mut self, done: &[String], failure: Option<String>, cx: &mut Context<Self>) {
        let index = self
            .selected
            .as_deref()
            .and_then(|id| self.notifications.iter().position(|n| n.id == id));
        let dismissed = &mut self.dismissed;
        self.notifications.retain(|n| {
            let gone = done.contains(&n.id);
            if gone {
                dismissed.insert((n.id.clone(), n.updated_at.clone()));
            }
            !gone
        });
        if self.selected().is_none() {
            // The next one down, so reading the inbox moves forward.
            self.selected = index
                .and_then(|i| {
                    self.notifications
                        .get(i)
                        .or_else(|| self.notifications.last())
                })
                .map(|n| n.id.clone());
        }
        self.notice = match failure {
            Some(why) => Some((false, why.into())),
            None if done.len() > 1 => Some((true, format!("Marked {} read.", done.len()).into())),
            None => None,
        };
        cx.notify();
    }

    /// Marks every listed notification read: the repository's, or every
    /// account's.
    pub fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        if let (InboxScope::Everywhere, Some(view)) = (self.scope(), self.everywhere().cloned()) {
            view.update(cx, GlobalInboxView::mark_all_read);
            return;
        }
        let ids = self.notifications.iter().map(|n| n.id.clone()).collect();
        self.mark_read(ids, cx);
    }

    /// Shows the selected pull request or issue in Bonsai, and marks it
    /// read.
    pub fn open(&mut self, cx: &mut Context<Self>) {
        let Some(notification) = self.selected() else {
            return;
        };
        let event = match (notification.subject, notification.number) {
            (NotificationSubject::PullRequest, Some(number)) => InboxEvent::OpenPull(number),
            (NotificationSubject::Issue, Some(number)) => InboxEvent::OpenIssue(number),
            _ => return,
        };
        let id = notification.id.clone();
        self.mark_read(vec![id], cx);
        cx.emit(event);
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

    /// The selected notification, with what can be done with it.
    pub fn render_detail(view: &Entity<Self>, cx: &mut App) -> AnyElement {
        let everywhere = {
            let this = view.read(cx);
            (this.scope() == InboxScope::Everywhere)
                .then(|| this.everywhere().cloned())
                .flatten()
        };
        if let Some(everywhere) = everywhere {
            return GlobalInboxView::render_detail(&everywhere, cx);
        }
        let entity = view.clone();
        view.update(cx, |this, cx| {
            let theme = UiTheme::read(cx).clone();
            let c = &theme.colors;
            let notice = this.notice.clone();
            let Some(notification) = this.selected().cloned() else {
                let detail = notice.map_or_else(
                    || "Pick a notification to see what it's about.".to_owned(),
                    |(_, text)| text.to_string(),
                );
                return Self::placeholder(LucideIcon::Inbox, "Nothing selected", &detail, cx);
            };
            let marking = this.marking.contains(&notification.id);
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
            let in_bonsai = match (notification.subject, notification.number) {
                (NotificationSubject::PullRequest, Some(_)) => Some("Open Pull Request"),
                (NotificationSubject::Issue, Some(_)) => Some("Open Issue"),
                _ => None,
            };
            let open = entity.clone();
            let read = entity.clone();
            let id = notification.id.clone();
            let actions = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .when_some(in_bonsai, |this, label| {
                    this.child(
                        Button::new("inbox.open")
                            .size(ButtonSize::Sm)
                            .label(label)
                            .on_click(move |_, _, cx| open.update(cx, Self::open)),
                    )
                })
                .when_some(notification.web_url.clone(), |this, url| {
                    this.child(
                        Button::new("inbox.browser")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::ExternalLink)
                                    .size(px(14.))
                                    .text_color(c.foreground),
                            )
                            .label("Open in Browser")
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                })
                .child(
                    Button::new("inbox.read")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .child(
                            lucide(LucideIcon::Check)
                                .size(px(14.))
                                .text_color(c.foreground),
                        )
                        .label(if marking {
                            "Marking…"
                        } else {
                            "Mark as Read"
                        })
                        .disabled(marking)
                        .on_click(move |_, _, cx| {
                            let id = id.clone();
                            read.update(cx, |this, cx| this.mark_read(vec![id], cx));
                        }),
                );
            div()
                .id("inbox.detail")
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
                                    lucide(subject_icon(notification.subject))
                                        .size(px(18.))
                                        .text_color(c.muted_foreground),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_lg()
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .child(notification.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(meta("About", subject_text(&notification)))
                                .child(meta("Why", notification.reason.clone()))
                                .child(meta("Updated", when(&notification.updated_at))),
                        )
                        .child(actions)
                        .when_some(notice, |this, (ok, text)| {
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
                        }),
                )
                .into_any_element()
        })
    }
}

pub(crate) fn subject_icon(subject: NotificationSubject) -> LucideIcon {
    match subject {
        NotificationSubject::PullRequest => LucideIcon::GitPullRequest,
        NotificationSubject::Issue => LucideIcon::CircleDot,
        NotificationSubject::Release => LucideIcon::Package,
        NotificationSubject::Commit => LucideIcon::GitCommitHorizontal,
        NotificationSubject::Other => LucideIcon::Bell,
    }
}

/// What a notification is about, such as `Pull request #42`.
pub(crate) fn subject_text(notification: &Notification) -> String {
    let kind = match notification.subject {
        NotificationSubject::PullRequest => "Pull request",
        NotificationSubject::Issue => "Issue",
        NotificationSubject::Release => "Release",
        NotificationSubject::Commit => "Commit",
        NotificationSubject::Other => "Repository",
    };
    match notification.number {
        Some(number) => format!("{kind} #{number}"),
        None => kind.to_owned(),
    }
}

impl Render for InboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let scope = self.scope();
        self.keep_list_focus(scope, window, cx);
        let everywhere = (scope == InboxScope::Everywhere)
            .then(|| self.everywhere().cloned())
            .flatten();
        let body = match &self.status {
            _ if everywhere.is_some() => everywhere
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            Status::Loading if self.notifications.is_empty() => Self::placeholder(
                LucideIcon::Inbox,
                "Reading your inbox…",
                "Unread notifications for this repository show here.",
                cx,
            ),
            Status::Unavailable(why) => {
                Self::placeholder(LucideIcon::Inbox, "No inbox here", why, cx)
            }
            Status::Failed(why) => Self::placeholder(
                LucideIcon::TriangleExclamationPoint,
                "Bonsai could not read your notifications",
                why,
                cx,
            ),
            _ if self.notifications.is_empty() => Self::placeholder(
                LucideIcon::CheckCheck,
                "All caught up",
                "No unread notifications for this repository.",
                cx,
            ),
            _ => {
                let mut list = self.list_keys.scrolls(
                    div()
                        .id("inbox.list")
                        .debug_selector(|| "inbox.list".into())
                        .size_full()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .py(px(4.)),
                );
                for (index, notification) in self.notifications.iter().enumerate() {
                    let id = notification.id.clone();
                    let is_selected = self.selected.as_deref() == Some(notification.id.as_str());
                    let marking = self.marking.contains(&notification.id);
                    list = list.child(
                        div()
                            .id(("inbox.row", index))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .mx(px(6.))
                            .my(px(1.))
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(marking, |this| this.opacity(0.5))
                            .when(is_selected, |this| this.bg(c.accent))
                            .hover(|s| s.bg(c.muted))
                            .on_click(cx.listener(move |this, _, _, cx| this.select(&id, cx)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(26.))
                                    .rounded(px(999.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(c.muted)
                                    .child(
                                        lucide(subject_icon(notification.subject))
                                            .size(px(14.))
                                            .text_color(c.muted_foreground),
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
                                            .child(notification.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_xs()
                                            .text_color(c.muted_foreground)
                                            .child(format!(
                                                "{} · {}",
                                                subject_text(notification),
                                                notification.reason
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(when(&notification.updated_at)),
                            ),
                    );
                }
                list.into_any_element()
            }
        };
        let (count, can_mark, loading) = match &everywhere {
            Some(view) => {
                let inbox = view.read(cx).inbox().read(cx);
                (inbox.unread(), inbox.unread() > 0, false)
            }
            None => (
                self.notifications.len(),
                !self.notifications.is_empty() && self.marking.is_empty(),
                self.task.is_some(),
            ),
        };
        let repository_available = !matches!(self.status, Status::Unavailable(_));
        let entity = cx.entity();
        let toggle = self.everywhere.is_some().then(|| {
            let value = match scope {
                InboxScope::Repository => "repository",
                InboxScope::Everywhere => "everywhere",
            };
            ToggleGroup::new("inbox.scope")
                .aria_label("Show notifications from")
                .segmented(true)
                .value([SharedString::from(value)])
                .item(
                    ToggleGroupItem::new("inbox.scope.repository", "repository")
                        .disabled(!repository_available)
                        .child("This Repository"),
                )
                .item(
                    ToggleGroupItem::new("inbox.scope.everywhere", "everywhere")
                        .child("Everywhere"),
                )
                .on_change(move |values, _, cx| {
                    let scope = match values.first().map(SharedString::as_ref) {
                        Some("repository") => InboxScope::Repository,
                        Some("everywhere") => InboxScope::Everywhere,
                        _ => return,
                    };
                    entity.update(cx, |this, cx| this.set_scope(scope, cx));
                })
        });
        let toolbar = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(44.))
            .px(px(12.))
            .border_b_1()
            .border_color(c.border)
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("Inbox"),
            )
            .when(count > 0, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(format!("· {count}")),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("inbox.refresh")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .child(
                        lucide(LucideIcon::RefreshCw)
                            .size(px(14.))
                            .text_color(c.foreground),
                    )
                    .disabled(loading)
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(
                Button::new("inbox.read-all")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .child(
                        lucide(LucideIcon::CheckCheck)
                            .size(px(14.))
                            .text_color(c.foreground),
                    )
                    .label("Mark All Read")
                    .disabled(!can_mark)
                    .on_click(cx.listener(|this, _, _, cx| this.mark_all_read(cx))),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            .when_some(toggle, |this, toggle| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .px(px(12.))
                        .py(px(8.))
                        .border_b_1()
                        .border_color(c.border)
                        .child(toggle),
                )
            })
            // The notifications below are as they were last read.
            .when_some(
                self.stale.clone().filter(|_| {
                    scope == InboxScope::Repository
                        && self.status == Status::Ready
                        && !self.notifications.is_empty()
                }),
                |this, why| this.child(crate::hosted::not_updated("inbox.stale", &why, cx)),
            )
            .child(
                // The list's pane takes the keyboard: see `list_keys`.
                self.list_keys
                    .pane(div().flex_1().min_h_0(), cx, Self::move_selection)
                    .child(body),
            )
    }
}
