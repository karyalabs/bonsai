//! The Everywhere Inbox: every account's unread notifications, grouped by
//! repository. One that's cloned here opens in its tab, at the pull request
//! or issue; one that isn't offers Clone and Open in Browser. On Welcome it
//! is a compact card with the actions on each row.

use std::{collections::HashMap, path::PathBuf};

use crate::list_keys::{ListKeys, ListMove};
use bonsai_providers::{Notification, NotificationSubject};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    global_inbox::{GlobalInbox, ItemId, notification_key},
    inbox_view::{subject_icon, subject_text},
    releases_view::when,
    remote_browser::local_clones,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        theme::UiTheme,
    },
};

/// How many rows the Welcome card shows.
const COMPACT_ROWS: usize = 6;

/// What the Everywhere Inbox asks the workspace to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GlobalInboxEvent {
    /// Open this clone, at a pull request or issue when there's a number.
    Open {
        path: PathBuf,
        subject: NotificationSubject,
        number: Option<u64>,
    },
    /// Clone this URL.
    Clone(String),
}

pub struct GlobalInboxView {
    inbox: Entity<GlobalInbox>,
    selected: Option<ItemId>,
    /// The keyboard in the list.
    list_keys: ListKeys,
    /// Local clones by `host/path`.
    local: HashMap<String, PathBuf>,
    /// The paths `local` was read from.
    scanned: Vec<PathBuf>,
    notice: Option<(bool, SharedString)>,
    /// Rows on Welcome, with their actions inline.
    compact: bool,
    scan: Option<Task<()>>,
    _observe: Subscription,
}

impl EventEmitter<GlobalInboxEvent> for GlobalInboxView {}

impl GlobalInboxView {
    pub fn new(inbox: Entity<GlobalInbox>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&inbox, |this, _, cx| {
            if this.selected().is_none() {
                this.selected = this.first(cx);
            }
            cx.notify();
        });
        let mut this = Self {
            inbox,
            selected: None,
            list_keys: ListKeys::default(),
            local: HashMap::new(),
            scanned: Vec::new(),
            notice: None,
            compact: false,
            scan: None,
            _observe: observe,
        };
        this.selected = this.first(cx);
        this
    }

    #[must_use]
    pub fn inbox(&self) -> &Entity<GlobalInbox> {
        &self.inbox
    }

    pub fn set_compact(&mut self, compact: bool) {
        self.compact = compact;
    }

    fn first(&self, cx: &App) -> Option<ItemId> {
        let groups = self.inbox.read(cx).groups();
        let group = groups.first()?;
        Some((
            group.account.clone(),
            group.notifications.first()?.id.clone(),
        ))
    }

    /// Finds which repositories are cloned here, among `paths`: the
    /// recent ones and the open tabs.
    pub fn set_local_paths(&mut self, mut paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        paths.sort();
        paths.dedup();
        if paths == self.scanned {
            return;
        }
        self.scanned.clone_from(&paths);
        let scan = cx.background_spawn(async move { local_clones(&paths) });
        self.scan = Some(cx.spawn(async move |this, cx| {
            let local = scan.await;
            let _ = this.update(cx, |this, cx| {
                this.local = local;
                this.scan = None;
                cx.notify();
            });
        }));
    }

    /// Where a notification's repository is cloned here, if it is.
    #[must_use]
    pub fn local_path(&self, notification: &Notification) -> Option<&PathBuf> {
        self.local.get(&notification_key(notification)?)
    }

    #[must_use]
    pub fn selected_id(&self) -> Option<&ItemId> {
        self.selected.as_ref()
    }

    fn selected(&self) -> Option<&ItemId> {
        self.selected.as_ref()
    }

    /// Moves the selection through the notifications of every
    /// repository as a key in the list asks, and scrolls its row into
    /// view.
    pub(crate) fn move_selection(&mut self, to: ListMove, _held: bool, cx: &mut Context<Self>) {
        let inbox = self.inbox.read(cx);
        // The list's children: what couldn't be read, then each
        // repository's heading and its notifications.
        let mut child = inbox.errors().len();
        let mut rows: Vec<(usize, ItemId)> = Vec::new();
        for group in inbox.groups() {
            child += 1;
            for notification in &group.notifications {
                rows.push((child, (group.account.clone(), notification.id.clone())));
                child += 1;
            }
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|selected| rows.iter().position(|(_, item)| item == selected));
        let Some((child, item)) = to
            .from(current, rows.len())
            .and_then(|at| rows.into_iter().nth(at))
        else {
            return;
        };
        // The first row's heading shows with it.
        self.list_keys
            .reveal(if to == ListMove::First { 0 } else { child });
        self.select(item, cx);
    }

    /// Whether the keyboard is on the list.
    pub(crate) fn list_focused(&self, window: &Window) -> bool {
        self.list_keys.is_focused(window)
    }

    /// Gives the list the keyboard, so the arrow keys move through it.
    pub fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_keys.focus(window, cx);
    }

    pub fn select(&mut self, item: ItemId, cx: &mut Context<Self>) {
        self.selected = Some(item);
        self.notice = None;
        cx.notify();
    }

    /// Opens a notification where it lives: its clone's tab, at the pull
    /// request or issue, marking it read. Without a clone it's only
    /// selected, for Clone or Open in Browser.
    pub fn open(&mut self, item: &ItemId, cx: &mut Context<Self>) {
        let Some(notification) = self.inbox.read(cx).find(&item.0, &item.1).cloned() else {
            return;
        };
        self.select(item.clone(), cx);
        let Some(path) = self.local_path(&notification).cloned() else {
            return;
        };
        let number = match notification.subject {
            NotificationSubject::PullRequest | NotificationSubject::Issue => notification.number,
            _ => None,
        };
        self.mark_read(item.clone(), cx);
        cx.emit(GlobalInboxEvent::Open {
            path,
            subject: notification.subject,
            number,
        });
    }

    pub fn mark_read(&mut self, item: ItemId, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        self.inbox.update(cx, |inbox, cx| {
            inbox.mark_read(&item.0, vec![item.1.clone()], cx, move |failure, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.notice = failure.map(|why| (false, why.into()));
                    cx.notify();
                });
            });
        });
    }

    pub fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        self.inbox.update(cx, |inbox, cx| {
            inbox.mark_all_read(cx, move |failure, cx| {
                let _ = view.update(cx, |this, cx| {
                    if let Some(why) = failure.clone() {
                        this.notice = Some((false, why.into()));
                    }
                    cx.notify();
                });
            });
        });
    }

    /// The clone URL of a notification's repository, over HTTPS.
    fn clone_url(notification: &Notification) -> Option<String> {
        notification
            .repository_url
            .as_ref()
            .map(|url| format!("{}.git", url.trim_end_matches('/')))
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
                    .max_w(px(360.))
                    .text_center()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child(detail.to_owned()),
            )
            .into_any_element()
    }

    /// The buttons for a notification: open it here, or clone it, and the
    /// browser.
    fn actions(
        view: &Entity<Self>,
        item: &ItemId,
        notification: &Notification,
        local: bool,
        small: bool,
        cx: &App,
    ) -> gpui_kit::Div {
        let c = &UiTheme::read(cx).colors;
        let suffix = format!("{}.{}", item.0, item.1);
        let size = if small {
            ButtonSize::Xs
        } else {
            ButtonSize::Sm
        };
        let open_label = match (notification.subject, notification.number) {
            (NotificationSubject::PullRequest, Some(_)) => "Open Pull Request",
            (NotificationSubject::Issue, Some(_)) => "Open Issue",
            _ => "Open Repository",
        };
        let mut actions = div().flex().flex_wrap().items_center().gap(px(6.));
        if local {
            let open = view.clone();
            let item = item.clone();
            actions = actions.child(
                Button::new(SharedString::from(format!(
                    "inbox.everywhere.open.{suffix}"
                )))
                .size(size)
                .label(if small { "Open" } else { open_label })
                .on_click(move |_, _, cx| open.update(cx, |this, cx| this.open(&item, cx))),
            );
        } else if let Some(url) = Self::clone_url(notification) {
            let clone = view.clone();
            actions = actions.child(
                Button::new(SharedString::from(format!(
                    "inbox.everywhere.clone.{suffix}"
                )))
                .size(size)
                .variant(if small {
                    ButtonVariant::Outline
                } else {
                    ButtonVariant::Default
                })
                .child(
                    lucide(LucideIcon::ArrowDownToLine)
                        .size(px(14.))
                        .text_color(c.foreground),
                )
                .label("Clone…")
                .on_click(move |_, _, cx| {
                    let url = url.clone();
                    clone.update(cx, |_, cx| cx.emit(GlobalInboxEvent::Clone(url)));
                }),
            );
        }
        if let Some(url) = notification.web_url.clone() {
            actions = actions.child(
                Button::new(SharedString::from(format!(
                    "inbox.everywhere.browser.{suffix}"
                )))
                .variant(ButtonVariant::Outline)
                .size(size)
                .child(
                    lucide(LucideIcon::ExternalLink)
                        .size(px(14.))
                        .text_color(c.foreground),
                )
                .when(!small, |this| this.label("Open in Browser"))
                .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        actions
    }

    /// The selected notification, with what can be done with it.
    pub fn render_detail(view: &Entity<Self>, cx: &mut App) -> AnyElement {
        let this = view.read(cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let notice = this.notice.clone();
        let found = this
            .selected()
            .cloned()
            .and_then(|item| Some((this.inbox.read(cx).find(&item.0, &item.1)?.clone(), item)));
        let Some((notification, item)) = found else {
            let detail = notice.map_or_else(
                || "Pick a notification to see what it's about.".to_owned(),
                |(_, text)| text.to_string(),
            );
            return Self::placeholder(LucideIcon::Inbox, "Nothing selected", &detail, cx);
        };
        let local = this.local_path(&notification).cloned();
        let marking = this.inbox.read(cx).is_marking(&item.0, &item.1);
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
        let read = view.clone();
        let read_item = item.clone();
        let actions = Self::actions(view, &item, &notification, local.is_some(), false, cx).child(
            Button::new("inbox.everywhere.read")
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
                    let item = read_item.clone();
                    read.update(cx, |this, cx| this.mark_read(item, cx));
                }),
        );
        let repository = notification
            .repository
            .clone()
            .unwrap_or_else(|| "Unknown repository".to_owned());
        let place = match &local {
            Some(path) => format!("Cloned at {}", path.display()),
            None => "Not cloned on this Mac".to_owned(),
        };
        div()
            .id("inbox.everywhere.detail")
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
                            .child(meta("Repository", repository))
                            .child(meta("Here", place))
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
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let inbox = self.inbox.read(cx);
        if !inbox.has_accounts() {
            return Self::placeholder(
                LucideIcon::Inbox,
                "No inbox to read",
                "Connect an account in Accounts to see your notifications from every repository here: review requests and news on your pull requests.",
                cx,
            );
        }
        let groups = inbox.groups();
        let errors = inbox.errors();
        if groups.is_empty() {
            if inbox.is_loading() {
                return Self::placeholder(
                    LucideIcon::Inbox,
                    "Reading your inbox…",
                    "Unread notifications from every repository show here.",
                    cx,
                );
            }
            if let Some(error) = errors.first() {
                return Self::placeholder(
                    LucideIcon::TriangleExclamationPoint,
                    "Bonsai could not read your notifications",
                    error,
                    cx,
                );
            }
            return Self::placeholder(
                LucideIcon::CheckCheck,
                "All caught up",
                "No unread notifications in any repository.",
                cx,
            );
        }
        let view = cx.entity();
        let compact = self.compact;
        let mut list = div()
            .id("inbox.everywhere.list")
            .flex()
            .flex_col()
            .py(px(4.))
            .when(!compact, |this| this.size_full().overflow_y_scroll());
        // On Welcome the rows aren't selected: nothing for keys to move.
        if !compact {
            list = self.list_keys.scrolls(list);
        }
        for error in &errors {
            list = list.child(
                div()
                    .mx(px(12.))
                    .my(px(4.))
                    .text_xs()
                    .text_color(c.destructive)
                    .child(error.clone()),
            );
        }
        let mut rows = 0;
        let total: usize = groups.iter().map(|g| g.notifications.len()).sum();
        for (group_index, group) in groups.iter().enumerate() {
            if compact && rows >= COMPACT_ROWS {
                break;
            }
            let local = group
                .notifications
                .first()
                .and_then(|n| self.local_path(n))
                .is_some();
            let name = if group.repository.is_empty() {
                "Elsewhere".to_owned()
            } else {
                group.repository.clone()
            };
            list = list.child(
                div()
                    .id(("inbox.everywhere.group", group_index))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(14.))
                    .pt(px(if group_index == 0 { 6. } else { 12. }))
                    .pb(px(4.))
                    .child(
                        lucide(if local {
                            LucideIcon::FolderGit2
                        } else {
                            LucideIcon::Globe
                        })
                        .size(px(13.))
                        .text_color(c.muted_foreground),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(group.host.clone()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .px(px(6.))
                            .rounded(px(999.))
                            .bg(c.muted)
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(group.notifications.len().to_string()),
                    ),
            );
            for notification in &group.notifications {
                if compact && rows >= COMPACT_ROWS {
                    break;
                }
                let item: ItemId = (group.account.clone(), notification.id.clone());
                let is_selected = !compact && self.selected.as_ref() == Some(&item);
                let marking = inbox.is_marking(&item.0, &item.1);
                let click = item.clone();
                let mut row = div()
                    .id(SharedString::from(format!(
                        "inbox.everywhere.row.{}.{}",
                        item.0, item.1
                    )))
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
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.compact {
                            this.open(&click, cx);
                        } else {
                            this.select(click.clone(), cx);
                        }
                    }))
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
                    );
                if compact {
                    row = row.child(Self::actions(&view, &item, notification, local, true, cx));
                }
                list = list.child(row);
                rows += 1;
            }
        }
        if compact && total > rows {
            list = list.child(
                div()
                    .px(px(14.))
                    .py(px(6.))
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(format!(
                        "{} more in Inbox, from any repository's sidebar.",
                        total - rows
                    )),
            );
        }
        list.into_any_element()
    }
}

impl Render for GlobalInboxView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.compact {
            // The list's pane takes the keyboard: see `list_keys`.
            return self
                .list_keys
                .pane(div().size_full(), cx, Self::move_selection)
                .child(self.render_list(cx));
        }
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let unread = self.inbox.read(cx).unread();
        let can_mark = unread > 0;
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(c.muted_foreground)
                            .child("Inbox"),
                    )
                    .when(unread > 0, |this| {
                        this.child(
                            div()
                                .px(px(6.))
                                .rounded(px(999.))
                                .bg(c.muted)
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(unread.to_string()),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("welcome.inbox.refresh")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .child(
                                lucide(LucideIcon::RefreshCw)
                                    .size(px(13.))
                                    .text_color(c.foreground),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.inbox.update(cx, GlobalInbox::refresh);
                            })),
                    )
                    .child(
                        Button::new("welcome.inbox.read-all")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .label("Mark All Read")
                            .disabled(!can_mark)
                            .on_click(cx.listener(|this, _, _, cx| this.mark_all_read(cx))),
                    ),
            )
            .child(
                div()
                    .p(px(4.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(c.border)
                    .child(self.render_list(cx)),
            )
    }
}
