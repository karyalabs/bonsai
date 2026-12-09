//! Browsing an account's remote repositories (CONTEXT.md: Remote
//! repository), with search, paging, the ones already cloned marked, and
//! one-click clone; beyond its own, where the host can, its starred ones, a
//! search of the whole host and one organization's; and its open pull
//! requests across every repository: the ones waiting for its review, and
//! the ones it opened.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use bonsai_providers::{
    HttpClient, InvolvedPull, Involvement, ItemState, RemoteRepository, RepositoryQuery,
    RepositoryScope,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::{Accounts, Connected, account_provider},
    ui::{
        button::{Button, ButtonSize, ButtonVariant, style_button},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        menu::{Menu, MenuItem, MenuState},
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

pub enum RemoteBrowserEvent {
    /// Clone this URL.
    Clone(String),
    /// Already cloned here: open it.
    Open(PathBuf),
    /// Already cloned here: open it at this pull request.
    OpenPull(PathBuf, u64),
    ManageAccounts,
}

/// `host/path` for a clone URL in any of Git's forms, lowercase and without
/// `.git`, so HTTPS and SSH URLs of one repository compare equal.
#[must_use]
pub fn repository_key(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        // ssh://host:22/path: the port is not part of the identity.
        let host = if url.starts_with("ssh://") {
            host.split(':').next()?
        } else {
            host
        };
        (host, path)
    } else {
        // scp-like: user@host:path
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        (
            authority.rsplit_once('@').map_or(authority, |(_, h)| h),
            path,
        )
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    (!host.is_empty() && !path.is_empty()).then(|| {
        format!(
            "{}/{}",
            host.to_ascii_lowercase(),
            path.to_ascii_lowercase()
        )
    })
}

/// The remote URLs of local repositories, by [`repository_key`].
pub(crate) fn local_clones(paths: &[PathBuf]) -> HashMap<String, PathBuf> {
    let mut found = HashMap::new();
    for path in paths {
        let Ok(output) = std::process::Command::new("git")
            .args(["config", "--get-regexp", r"^remote\..*\.url$"])
            .current_dir(path)
            .output()
        else {
            continue;
        };
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some(key) = line
                .split_once(' ')
                .and_then(|(_, url)| repository_key(url))
            {
                found.entry(key).or_insert_with(|| path.clone());
            }
        }
    }
    found
}

/// A count as GitHub shows one: `950`, `1.2k`, `52k`.
fn short_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..10_000 => {
            let tenths = n / 100;
            if tenths.is_multiple_of(10) {
                format!("{}k", tenths / 10)
            } else {
                format!("{}.{}k", tenths / 10, tenths % 10)
            }
        }
        _ => format!("{}k", n / 1_000),
    }
}

/// What the browser lists for the selected account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Showing {
    Repositories,
    /// Open pull requests in any repository that ask for its review.
    ReviewRequests,
    /// Open pull requests it opened, in any repository.
    Authored,
}

pub struct RemoteBrowser {
    accounts: Accounts,
    client: Arc<dyn HttpClient>,
    selected: usize,
    showing: Showing,
    pulls: Vec<InvolvedPull>,
    search: Entity<InputState>,
    /// Where to look for repositories, when the host can look beyond the
    /// account's own.
    scope: RepositoryScope,
    /// The selected account's organizations (groups on GitLab).
    organizations: Vec<String>,
    organization_menu: Entity<MenuState>,
    repositories: Vec<RemoteRepository>,
    next: Option<String>,
    loading: bool,
    error: Option<SharedString>,
    use_ssh: bool,
    local: HashMap<String, PathBuf>,
    /// Ignores results from a search that has since changed.
    generation: u64,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RemoteBrowserEvent> for RemoteBrowser {}

impl RemoteBrowser {
    pub fn new(
        accounts: Accounts,
        client: Arc<dyn HttpClient>,
        recents: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search repositories"));
        let subscriptions = vec![cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.reload_after(Duration::from_millis(300), cx);
            }
        })];
        let organization_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(240.)));
        let mut this = Self {
            accounts,
            client,
            selected: 0,
            showing: Showing::Repositories,
            pulls: Vec::new(),
            search,
            scope: RepositoryScope::Mine,
            organizations: Vec::new(),
            organization_menu,
            repositories: Vec::new(),
            next: None,
            loading: false,
            error: None,
            use_ssh: false,
            local: HashMap::new(),
            generation: 0,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        let scan = cx.background_spawn(async move { local_clones(&recents) });
        this.tasks.push(cx.spawn(async move |this, cx| {
            let local = scan.await;
            let _ = this.update(cx, |this, cx| {
                this.local = local;
                cx.notify();
            });
        }));
        this.load_organizations(cx);
        this.reload(cx);
        this
    }

    #[must_use]
    pub fn repositories(&self) -> &[RemoteRepository] {
        &self.repositories
    }

    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    #[must_use]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    #[must_use]
    pub fn local_path(&self, repository: &RemoteRepository) -> Option<&PathBuf> {
        [Some(&repository.clone_https), repository.clone_ssh.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|url| self.local.get(&repository_key(url)?))
    }

    fn account(&self) -> Option<&Connected> {
        self.accounts.list().get(self.selected)
    }

    /// The selected account's host by its name, such as GitHub.
    fn host_name(&self) -> String {
        self.account().map_or_else(
            || "the host".to_owned(),
            |c| crate::hosted::host_name(&c.account.host),
        )
    }

    pub fn select_account(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = index;
        if !self.can_list_pulls() {
            self.showing = Showing::Repositories;
        } else if self.showing == Showing::ReviewRequests && !self.can_list_review_requests() {
            self.showing = Showing::Authored;
        }
        self.scope = RepositoryScope::Mine;
        self.name_search(window, cx);
        self.load_organizations(cx);
        self.reload(cx);
    }

    #[must_use]
    pub fn scope(&self) -> &RepositoryScope {
        &self.scope
    }

    #[must_use]
    pub fn organizations(&self) -> &[String] {
        &self.organizations
    }

    /// Whether the selected account's provider can look beyond the
    /// account's own repositories.
    fn can_discover(&self) -> bool {
        self.account().is_some_and(|connected| {
            account_provider(&connected.account, self.client.clone()).can_discover()
        })
    }

    /// Looks in `scope` instead, keeping the search.
    pub fn set_scope(
        &mut self,
        scope: RepositoryScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scope == scope {
            return;
        }
        self.scope = scope;
        self.name_search(window, cx);
        self.reload(cx);
    }

    /// Says in the search field what a search looks through.
    fn name_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = match &self.scope {
            RepositoryScope::Mine => "Search repositories".to_owned(),
            RepositoryScope::Starred => "Search starred repositories".to_owned(),
            RepositoryScope::Everywhere => format!("Search {} repositories", self.host_name()),
            RepositoryScope::Organization(org) => format!("Search {org}"),
        };
        self.search.update(cx, |search, cx| {
            search.set_placeholder(placeholder, window, cx);
        });
    }

    /// Fetches the selected account's organizations for the scope menu.
    fn load_organizations(&mut self, cx: &mut Context<Self>) {
        self.organizations.clear();
        self.fill_organization_menu(cx);
        if !self.can_discover() {
            return;
        }
        let Some(connected) = self.account().cloned() else {
            return;
        };
        let Some(token) = self
            .accounts
            .token(&connected)
            .or_else(|| crate::http::replaying().then(|| bonsai_keychain::Secret::new("")))
        else {
            return;
        };
        let api = connected.api_token(&token);
        let provider = account_provider(&connected.account, self.client.clone());
        let selected = self.selected;
        self.tasks.push(cx.spawn(async move |this, cx| {
            // The menu is a shortcut: without it the other scopes still work.
            let organizations = provider.organizations(&api).await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if this.selected == selected {
                    this.organizations = organizations;
                    this.fill_organization_menu(cx);
                    cx.notify();
                }
            });
        }));
    }

    fn fill_organization_menu(&mut self, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        let current = match &self.scope {
            RepositoryScope::Organization(org) => Some(org.clone()),
            _ => None,
        };
        let items: Vec<MenuItem> = self
            .organizations
            .iter()
            .enumerate()
            .map(|(index, org)| {
                let view = view.clone();
                let scope = RepositoryScope::Organization(org.clone());
                MenuItem::new(("remote.org", index), org.clone())
                    .radio(true)
                    .checked(current.as_ref() == Some(org))
                    .on_click(move |_, window, cx| {
                        let scope = scope.clone();
                        let _ = view.update(cx, |this, cx| this.set_scope(scope, window, cx));
                    })
            })
            .collect();
        self.organization_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    #[must_use]
    pub fn showing(&self) -> Showing {
        self.showing
    }

    /// The listed pull requests, when showing review requests or the
    /// account's own.
    #[must_use]
    pub fn pulls(&self) -> &[InvolvedPull] {
        &self.pulls
    }

    /// Whether the selected account's provider can list pull requests
    /// across repositories.
    fn can_list_pulls(&self) -> bool {
        self.account().is_some_and(|connected| {
            account_provider(&connected.account, self.client.clone()).can_list_involved()
        })
    }

    /// Whether the selected account's provider can also list the pull
    /// requests that ask it for a review: Bitbucket can't.
    fn can_list_review_requests(&self) -> bool {
        self.account().is_some_and(|connected| {
            account_provider(&connected.account, self.client.clone()).can_list_review_requests()
        })
    }

    pub fn show(&mut self, showing: Showing, cx: &mut Context<Self>) {
        if showing == Showing::ReviewRequests && !self.can_list_review_requests() {
            return;
        }
        if self.showing != showing {
            self.showing = showing;
            self.reload(cx);
        }
    }

    /// Where a pull request's repository is cloned on this Mac, if it is.
    #[must_use]
    pub fn pull_path(&self, pull: &InvolvedPull) -> Option<&PathBuf> {
        let account = &self.account()?.account;
        if account.kind == bonsai_providers::ProviderKind::AzureDevOps {
            // Azure DevOps remotes come in many shapes for one repository:
            // `dev.azure.com/{org}/{project}/_git/{repo}`, the older
            // `{org}.visualstudio.com`, `v3/` paths over SSH, a server's
            // collection with or without its base path, and none of them
            // minds case. Read each clone's remote the way the rest of
            // Bonsai does and compare names.
            let instance = bonsai_providers::azure::Instance::parse(&account.api_url)?;
            return self.local.iter().find_map(|(key, path)| {
                let url = format!("https://{key}");
                let name = if instance.is_server() {
                    instance.repository(&url)?
                } else {
                    let (host, name) = bonsai_providers::hosted_repository(&url)?;
                    (host == bonsai_providers::azure::HOST).then_some(name)?
                };
                (name.to_lowercase() == pull.repository.to_lowercase()).then_some(path)
            });
        }
        self.local
            .get(&format!("{}/{}", account.host, pull.repository).to_ascii_lowercase())
    }

    fn reload_after(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.tasks.push(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.reload(cx);
                }
            });
        }));
    }

    /// Fetches the first page for the current account and search, or its
    /// pull requests.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.fill_organization_menu(cx);
        self.repositories.clear();
        self.pulls.clear();
        self.next = None;
        match self.showing {
            Showing::Repositories => self.fetch(None, cx),
            Showing::ReviewRequests => self.fetch_pulls(Involvement::ReviewRequested, cx),
            Showing::Authored => self.fetch_pulls(Involvement::Authored, cx),
        }
    }

    fn fetch_pulls(&mut self, involvement: Involvement, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.error = None;
        let Some(connected) = self.account().cloned() else {
            self.loading = false;
            cx.notify();
            return;
        };
        let Some(token) = self
            .accounts
            .token(&connected)
            .or_else(|| crate::http::replaying().then(|| bonsai_keychain::Secret::new("")))
        else {
            self.loading = false;
            self.error = Some("This account has no token. Sign in again in Accounts.".into());
            cx.notify();
            return;
        };
        self.loading = true;
        let api = connected.api_token(&token);
        let provider = account_provider(&connected.account, self.client.clone());
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.involved_pull_requests(&api, involvement).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(pulls) => this.pulls = pulls,
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if let Some(next) = self.next.take() {
            self.fetch(Some(next), cx);
        }
    }

    fn fetch(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.error = None;
        let Some(connected) = self.account().cloned() else {
            self.loading = false;
            cx.notify();
            return;
        };
        let Some(token) = self
            .accounts
            .token(&connected)
            .or_else(|| crate::http::replaying().then(|| bonsai_keychain::Secret::new("")))
        else {
            self.loading = false;
            self.error = Some("This account has no token. Sign in again in Accounts.".into());
            cx.notify();
            return;
        };
        self.loading = true;
        let api = connected.api_token(&token);
        let provider = account_provider(&connected.account, self.client.clone());
        let query = RepositoryQuery {
            search: self.search.read(cx).value().trim().to_owned(),
            cursor,
        };
        let scope = self.scope.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.discover_repositories(&api, &scope, &query).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(page) => {
                        this.repositories.extend(page.items);
                        this.next = page.next;
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_row(
        &self,
        index: usize,
        repository: &RemoteRepository,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let local = self.local_path(repository).cloned();
        let url = if self.use_ssh {
            repository
                .clone_ssh
                .clone()
                .unwrap_or_else(|| repository.clone_https.clone())
        } else {
            repository.clone_https.clone()
        };
        let mut meta = Vec::new();
        if let Some(stars) = repository.stars.filter(|n| *n > 0) {
            meta.push(format!("★ {}", short_count(stars)));
        }
        if let Some(language) = &repository.language {
            meta.push(language.clone());
        }
        if repository.private {
            meta.push("Private".to_owned());
        }
        if repository.fork {
            meta.push("Fork".to_owned());
        }
        if repository.archived {
            meta.push("Archived".to_owned());
        }
        let updated = repository.updated_at.clone();
        if let Some(at) = updated.as_deref().and_then(crate::hosted::parse_time) {
            meta.push(format!("Updated {}", crate::activity_panel::ago(at)));
        } else if let Some(updated) = &updated {
            meta.push(format!("Updated {}", updated.get(..10).unwrap_or(updated)));
        }
        div()
            .id(("remote.row", index))
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(10.))
            .py(px(8.))
            .rounded(theme.radius.md)
            .hover(|this| this.bg(c.accent))
            .child(
                lucide(if repository.private {
                    LucideIcon::Lock
                } else {
                    LucideIcon::BookBookmark
                })
                .size(px(16.))
                .text_color(c.muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_sm()
                            .truncate()
                            .child(repository.full_name.clone()),
                    )
                    .when_some(repository.description.clone(), |this, description| {
                        this.child(
                            div()
                                .text_xs()
                                .truncate()
                                .text_color(c.muted_foreground)
                                .child(description),
                        )
                    })
                    .child(
                        div()
                            .id(("remote.row.meta", index))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(meta.join(" · "))
                            // The exact day the relative time stands for.
                            .when_some(
                                updated.map(|u| u.get(..10).unwrap_or(&u).to_owned()),
                                |this, day| {
                                    let tip = SharedString::from(format!("Updated {day}"));
                                    this.tooltip(move |_, cx| {
                                        crate::ui::tooltip::text_tooltip(tip.clone(), cx)
                                    })
                                },
                            ),
                    ),
            )
            .child(match local {
                Some(path) => Button::new(("remote.open", index))
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label("Open")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(RemoteBrowserEvent::Open(path.clone()));
                    })),
                None => Button::new(("remote.clone", index))
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label("Clone…")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(RemoteBrowserEvent::Clone(url.clone()));
                    })),
            })
    }
}

impl RemoteBrowser {
    fn render_pull(
        &self,
        index: usize,
        involved: &InvolvedPull,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let pull = &involved.pull;
        let local = self.pull_path(involved).cloned();
        let url = pull.web_url.clone();
        let number = pull.number;
        let mut meta = vec![format!("{} #{number}", involved.repository)];
        if self.showing == Showing::ReviewRequests && !pull.author.username.is_empty() {
            meta.push(format!("by {}", pull.author.username));
        }
        if pull.state == ItemState::Draft {
            meta.push("Draft".to_owned());
        }
        meta.push(format!(
            "updated {}",
            crate::releases_view::when(&pull.updated_at)
        ));
        if let Some(comments) = pull.comments.filter(|n| *n > 0) {
            meta.push(match comments {
                1 => "1 comment".to_owned(),
                n => format!("{n} comments"),
            });
        }
        div()
            .id(("remote.pull", index))
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(10.))
            .py(px(8.))
            .rounded(theme.radius.md)
            .hover(|this| this.bg(c.accent))
            .child(
                lucide(if pull.state == ItemState::Draft {
                    LucideIcon::GitPullRequestDraft
                } else {
                    LucideIcon::GitPullRequest
                })
                .size(px(16.))
                .text_color(if pull.state == ItemState::Draft {
                    c.muted_foreground
                } else {
                    c.success
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_sm().truncate().child(pull.title.clone()))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(c.muted_foreground)
                            .child(meta.join(" · ")),
                    ),
            )
            .child(
                Button::new(("remote.pull.web", index))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .aria_label("Open in Browser")
                    .child(
                        lucide(LucideIcon::ExternalLink)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    )
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            )
            .when_some(local, |row, path| {
                row.child(
                    Button::new(("remote.pull.open", index))
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label("Open")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(RemoteBrowserEvent::OpenPull(path.clone(), number));
                        })),
                )
            })
    }
}

impl RemoteBrowser {
    /// Where to look: the account's own repositories, its starred ones, the
    /// whole host, or one of its organizations.
    fn render_scopes(&self, theme: &UiTheme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = &theme.colors;
        let key = match &self.scope {
            RepositoryScope::Mine => "mine",
            RepositoryScope::Starred => "starred",
            RepositoryScope::Everywhere => "everywhere",
            RepositoryScope::Organization(_) => "organization",
        };
        let organization = match &self.scope {
            RepositoryScope::Organization(org) => Some(org.clone()),
            _ => None,
        };
        let view = cx.entity().downgrade();
        let style = theme.clone();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                ToggleGroup::new("remote.scope")
                    .aria_label("Show")
                    .segmented(true)
                    .value([key])
                    .item(ToggleGroupItem::new("remote.scope.mine", "mine").child("Mine"))
                    .item(ToggleGroupItem::new("remote.scope.starred", "starred").child("Starred"))
                    .item(
                        ToggleGroupItem::new("remote.scope.everywhere", "everywhere")
                            .child("Everywhere"),
                    )
                    .on_change(move |values, window, cx| {
                        let scope = match values.first().map(SharedString::as_ref) {
                            Some("mine") => RepositoryScope::Mine,
                            Some("starred") => RepositoryScope::Starred,
                            Some("everywhere") => RepositoryScope::Everywhere,
                            _ => return,
                        };
                        let _ = view.update(cx, |this, cx| this.set_scope(scope, window, cx));
                    }),
            )
            // An organization narrows your own repositories; a search of
            // the whole host has nothing for it to narrow.
            .when(
                !self.organizations.is_empty() && self.scope != RepositoryScope::Everywhere,
                |this| {
                    let active = organization.is_some();
                    this.child(
                        Menu::new(&self.organization_menu, "Organization")
                            .trigger_style_with(move |button| {
                                style_button(
                                    button,
                                    false,
                                    if active {
                                        ButtonVariant::Secondary
                                    } else {
                                        ButtonVariant::Ghost
                                    },
                                    ButtonSize::Sm,
                                    &style,
                                )
                            })
                            .trigger(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .text_xs()
                                    .text_color(if active {
                                        c.foreground
                                    } else {
                                        c.muted_foreground
                                    })
                                    .child(
                                        lucide(LucideIcon::Users)
                                            .size(px(13.))
                                            .text_color(c.muted_foreground),
                                    )
                                    .child(
                                        organization.unwrap_or_else(|| "Organization".to_owned()),
                                    )
                                    .child(
                                        lucide(LucideIcon::ChevronDown)
                                            .size(px(12.))
                                            .text_color(c.muted_foreground),
                                    ),
                            ),
                    )
                },
            )
    }
}

impl Render for RemoteBrowser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let connected = !self.accounts.list().is_empty();
        // The heading follows what the list holds.
        let heading = if connected
            && self.showing == Showing::Repositories
            && self.scope == RepositoryScope::Everywhere
        {
            format!("All of {}", self.host_name())
        } else {
            "Your repositories".to_owned()
        };
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(c.muted_foreground)
                    .child(heading),
            )
            // With no account yet, Connect sits under the sentence that
            // explains it instead.
            .when(connected, |this| {
                this.child(
                    Button::new("remote.accounts")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .label("Accounts…")
                        .on_click(
                            cx.listener(|_, _, _, cx| cx.emit(RemoteBrowserEvent::ManageAccounts)),
                        ),
                )
            });
        if !connected {
            return div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(header)
                .child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child("Connect GitHub, GitLab, Bitbucket, Gitea or Azure DevOps to see your repositories here and clone them in one click."),
                )
                .child(
                    div().flex().child(
                        Button::new("remote.connect")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label("Connect an Account…")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(RemoteBrowserEvent::ManageAccounts);
                            })),
                    ),
                )
                .into_any_element();
        }
        let mut tabs = div().flex().flex_wrap().gap(px(6.));
        for (i, connected) in self.accounts.list().iter().enumerate() {
            tabs = tabs.child(
                Button::new(("remote.account", i))
                    .variant(if i == self.selected {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .size(ButtonSize::Sm)
                    .label(format!(
                        "{} · {}",
                        connected.account.username, connected.account.host
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_account(i, window, cx);
                    })),
            );
        }
        let showing = self.showing;
        let reviews = self.can_list_review_requests();
        let views = self.can_list_pulls().then(|| {
            let view = |id: &'static str, label: &'static str, which: Showing| {
                Button::new(id)
                    .variant(if showing == which {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .size(ButtonSize::Sm)
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.show(which, cx)))
            };
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .pt(px(2.))
                .border_t_1()
                .border_color(c.border)
                .child(view(
                    "remote.view.repositories",
                    "Repositories",
                    Showing::Repositories,
                ))
                .when(reviews, |this| {
                    this.child(view(
                        "remote.view.reviews",
                        "Review Requests",
                        Showing::ReviewRequests,
                    ))
                })
                .child(view(
                    "remote.view.authored",
                    "Your Pull Requests",
                    Showing::Authored,
                ))
        });
        let scopes = (showing == Showing::Repositories && self.can_discover())
            .then(|| self.render_scopes(&theme, cx));
        let mut list = div().flex().flex_col().gap(px(2.));
        if showing == Showing::Repositories {
            let repositories = self.repositories.clone();
            for (i, repository) in repositories.iter().enumerate() {
                list = list.child(self.render_row(i, repository, cx));
            }
        } else {
            let pulls = self.pulls.clone();
            for (i, pull) in pulls.iter().enumerate() {
                list = list.child(self.render_pull(i, pull, cx));
            }
        }
        let empty = match showing {
            Showing::Repositories => self.repositories.is_empty(),
            Showing::ReviewRequests | Showing::Authored => self.pulls.is_empty(),
        };
        let searching = !self.search.read(cx).value().trim().is_empty();
        let status = if self.loading {
            Some("Loading…".to_owned())
        } else if empty && self.error.is_none() {
            Some(match showing {
                Showing::Repositories => match &self.scope {
                    RepositoryScope::Everywhere if !searching => format!(
                        "Type to search every public repository on {}.",
                        self.host_name()
                    ),
                    RepositoryScope::Everywhere => format!(
                        "No repositories match \u{201c}{}\u{201d}.",
                        self.search.read(cx).value().trim()
                    ),
                    RepositoryScope::Starred if !searching => {
                        "You haven't starred any repositories.".to_owned()
                    }
                    // A long starred list is searched a stretch at a time.
                    _ if self.next.is_some() => "No repositories match so far.".to_owned(),
                    _ => "No repositories match.".to_owned(),
                },
                Showing::ReviewRequests => {
                    "No open pull requests are waiting for your review.".to_owned()
                }
                Showing::Authored => "You have no open pull requests.".to_owned(),
            })
        } else {
            None
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(header)
            .child(tabs)
            .children(views)
            .children(scopes)
            .when(showing == Showing::Repositories, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.search).aria_label("Search repositories")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_xs()
                                .id("remote.ssh.tip")
                                .tooltip(|_, cx| {
                                    crate::ui::tooltip::text_tooltip(
                                        "Use the SSH address instead of HTTPS".into(),
                                        cx,
                                    )
                                })
                                .child(
                                    Checkbox::new("remote.ssh")
                                        .checked(self.use_ssh)
                                        .aria_label("Clone with SSH")
                                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                            this.use_ssh = *checked;
                                            cx.notify();
                                        })),
                                )
                                .child("Clone with SSH"),
                        ),
                )
            })
            .when_some(self.error.clone(), |this, error| {
                // A failed search of the whole host is most likely the
                // connection; the host's own words are in the tooltip.
                let searching_everywhere =
                    showing == Showing::Repositories && self.scope == RepositoryScope::Everywhere;
                let message: SharedString = if searching_everywhere {
                    format!(
                        "Couldn't search {}. Check your connection.",
                        self.host_name()
                    )
                    .into()
                } else {
                    error.clone()
                };
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .id("remote.error")
                                .flex_1()
                                .text_sm()
                                .text_color(c.destructive)
                                .child(message)
                                .when(searching_everywhere, |this| {
                                    this.tooltip(move |_, cx| {
                                        crate::ui::tooltip::text_tooltip(error.clone(), cx)
                                    })
                                }),
                        )
                        .child(
                            Button::new("remote.retry")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .label("Try Again")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.error = None;
                                    this.reload(cx);
                                })),
                        ),
                )
            })
            .child(list)
            .when_some(status, |this, status| {
                this.child(div().text_sm().text_color(c.muted_foreground).child(status))
            })
            .when(self.next.is_some() && !self.loading, |this| {
                this.child(
                    Button::new("remote.more")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label("Load More")
                        .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{repository_key, short_count};

    #[test]
    fn counts_stars_briefly() {
        let shown: Vec<String> = [0, 950, 1_000, 1_250, 9_999, 52_400, 101_000]
            .into_iter()
            .map(short_count)
            .collect();
        assert_eq!(shown, ["0", "950", "1k", "1.2k", "9.9k", "52k", "101k"]);
    }

    #[test]
    fn https_and_ssh_urls_of_one_repository_match() {
        let key = Some("github.com/ada/engine".to_owned());
        for url in [
            "https://github.com/ada/engine.git",
            "https://ada@GitHub.com/Ada/Engine",
            "git@github.com:ada/engine.git",
            "ssh://git@github.com:22/ada/engine.git",
            "https://github.com/ada/engine/",
        ] {
            assert_eq!(repository_key(url), key, "{url}");
        }
        assert_eq!(
            repository_key("https://gitlab.com/group/sub/app.git").as_deref(),
            Some("gitlab.com/group/sub/app")
        );
        assert_eq!(repository_key("/Users/ada/repo"), None);
        assert_eq!(repository_key("../relative"), None);
    }
}

#[cfg(test)]
mod browse_tests {
    use std::sync::Mutex;

    use bonsai_keychain::{MemoryStore, Secret, TokenStore};
    use bonsai_providers::{Account, BoxFuture, ProviderKind, Request, Response};
    use gpui_kit::TestAppContext;

    use super::*;
    use crate::accounts::{SignInMethod, accounts_path};

    struct Pages(Mutex<Vec<String>>);

    fn repo(full: &str) -> String {
        format!(
            r#"{{"full_name":"{full}","name":"x","owner":{{"login":"ada"}},"description":"About {full}","private":true,"fork":false,"default_branch":"main","clone_url":"https://github.com/{full}.git","ssh_url":"git@github.com:{full}.git","html_url":"https://github.com/{full}","updated_at":"2026-11-10T09:00:00Z"}}"#
        )
    }

    impl HttpClient for Pages {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.0.lock().unwrap().push(request.url.clone());
            let page_two = request.url.contains("page=2");
            Box::pin(async move {
                Ok(if page_two {
                    Response {
                        status: 200,
                        headers: Vec::new(),
                        body: format!("[{}]", repo("ada/third")).into_bytes(),
                    }
                } else {
                    Response {
                        status: 200,
                        headers: vec![(
                            "Link".into(),
                            r#"<https://api.github.com/user/repos?page=2>; rel="next""#.into(),
                        )],
                        body: format!("[{},{}]", repo("ada/engine"), repo("ada/notes"))
                            .into_bytes(),
                    }
                })
            })
        }
    }

    #[gpui_kit::test]
    fn lists_pages_and_marks_local_clones(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        // A local clone of ada/notes, by its SSH URL.
        let local = dir.path().join("notes");
        std::fs::create_dir(&local).unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&local)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "git@github.com:Ada/notes.git"]);

        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(dir.path()), store);
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitHub,
                        host: "github.com".into(),
                        api_url: "https://api.github.com".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        let client = Arc::new(Pages(Mutex::new(Vec::new())));
        let shared: Arc<dyn HttpClient> = client.clone();
        let (browser, cx) = cx.add_window_view(|window, cx| {
            RemoteBrowser::new(accounts, shared, vec![local.clone()], window, cx)
        });
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| {
            let names: Vec<&str> = browser
                .repositories()
                .iter()
                .map(|r| r.full_name.as_str())
                .collect();
            assert_eq!(names, ["ada/engine", "ada/notes"]);
            assert_eq!(browser.local_path(&browser.repositories()[0]), None);
            assert_eq!(browser.local_path(&browser.repositories()[1]), Some(&local));
        });
        browser.update(cx, RemoteBrowser::load_more);
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| {
            assert_eq!(browser.repositories().len(), 3);
            assert!(!browser.is_loading());
        });
        let urls = client.0.lock().unwrap().clone();
        assert_eq!(
            urls.iter()
                .filter(|url| url.contains("/user/repos"))
                .count(),
            2,
            "{urls:?}"
        );
    }

    struct Searches(Mutex<Vec<String>>);

    impl HttpClient for Searches {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.0.lock().unwrap().push(request.url.clone());
            let body = if request.url.contains("review-requested") {
                r#"{"items":[
  {"number":42,"title":"Add the sync bar","user":{"login":"grace"},"state":"open","created_at":"2026-12-01T09:00:00Z",
   "updated_at":"2026-12-02T09:00:00Z","html_url":"https://github.com/ada/notes/pull/42","comments":2,
   "pull_request":{},"repository_url":"https://api.github.com/repos/ada/notes"},
  {"number":7,"title":"Faster graph","user":{"login":"linus"},"state":"open","created_at":"2026-11-30T09:00:00Z",
   "updated_at":"2026-12-01T09:00:00Z","html_url":"https://github.com/kernel/graph/pull/7","draft":true,
   "pull_request":{},"repository_url":"https://api.github.com/repos/kernel/graph"}
]}"#
            } else if request.url.contains("search/issues") {
                r#"{"items":[]}"#
            } else {
                "[]"
            };
            Box::pin(async move {
                Ok(Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.as_bytes().to_vec(),
                })
            })
        }
    }

    #[gpui_kit::test]
    fn lists_review_requests_across_repositories(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("notes");
        std::fs::create_dir(&local).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/notes.git",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&local)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(dir.path()), store);
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitHub,
                        host: "github.com".into(),
                        api_url: "https://api.github.com".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        let client = Arc::new(Searches(Mutex::new(Vec::new())));
        let shared: Arc<dyn HttpClient> = client.clone();
        let (browser, cx) = cx.add_window_view(|window, cx| {
            RemoteBrowser::new(accounts, shared, vec![local.clone()], window, cx)
        });
        cx.run_until_parked();
        browser.update(cx, |browser, cx| browser.show(Showing::ReviewRequests, cx));
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| {
            assert_eq!(browser.showing(), Showing::ReviewRequests);
            let rows: Vec<(&str, u64)> = browser
                .pulls()
                .iter()
                .map(|p| (p.repository.as_str(), p.pull.number))
                .collect();
            assert_eq!(rows, [("ada/notes", 42), ("kernel/graph", 7)]);
            assert_eq!(browser.pull_path(&browser.pulls()[0]), Some(&local));
            assert_eq!(browser.pull_path(&browser.pulls()[1]), None);
        });
        browser.update(cx, |browser, cx| browser.show(Showing::Authored, cx));
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| assert_eq!(browser.pulls(), []));
        assert!(
            client
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|url| url.contains("author%3A%40me"))
        );
    }

    /// Azure DevOps answers for one project with one pull request asking
    /// Ada for her vote.
    struct AzureAnswers;

    impl HttpClient for AzureAnswers {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            let body = if request.url.contains("/connectionData") {
                r#"{"authenticatedUser":{"id":"ada-id","providerDisplayName":"Ada","properties":{"Account":{"$value":"ada@fabrikam.com"}}}}"#
            } else if request.url.contains("/_apis/projects?") {
                r#"{"value":[{"id":"p1","name":"Fiber Cloud"}]}"#
            } else if request.url.contains("/_apis/git/pullrequests?") {
                r#"{"value":[{"repository":{"name":"app","project":{"name":"Fiber Cloud"}},"pullRequestId":22,"status":"active","createdBy":{"displayName":"Grace","uniqueName":"grace@fabrikam.com"},"creationDate":"2026-12-01T10:00:00Z","title":"Tabs","sourceRefName":"refs/heads/tabs","targetRefName":"refs/heads/main","reviewers":[{"id":"ada-id","vote":0}]}]}"#
            } else {
                "{}"
            };
            Box::pin(async move {
                Ok(Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.as_bytes().to_vec(),
                })
            })
        }
    }

    #[gpui_kit::test]
    fn opens_azure_devops_pull_requests_in_their_clone(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("app");
        std::fs::create_dir(&local).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "remote",
                "add",
                "origin",
                "https://fabrikam@dev.azure.com/fabrikam/Fiber%20Cloud/_git/app",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&local)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(dir.path()), store);
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::AzureDevOps,
                        host: "dev.azure.com".into(),
                        api_url: "https://dev.azure.com/fabrikam".into(),
                        username: "ada@fabrikam.com".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        let shared: Arc<dyn HttpClient> = Arc::new(AzureAnswers);
        let (browser, cx) = cx.add_window_view(|window, cx| {
            RemoteBrowser::new(accounts, shared, vec![local.clone()], window, cx)
        });
        cx.run_until_parked();
        browser.update(cx, |browser, cx| browser.show(Showing::ReviewRequests, cx));
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| {
            assert_eq!(browser.showing(), Showing::ReviewRequests);
            let rows: Vec<(&str, u64)> = browser
                .pulls()
                .iter()
                .map(|p| (p.repository.as_str(), p.pull.number))
                .collect();
            assert_eq!(rows, [("fabrikam/Fiber Cloud/app", 22)]);
            assert_eq!(browser.pull_path(&browser.pulls()[0]), Some(&local));
        });
        // The same repository, by the other addresses Azure DevOps gives it.
        for url in [
            "git@ssh.dev.azure.com:v3/fabrikam/Fiber%20Cloud/app",
            "https://fabrikam.visualstudio.com/Fiber%20Cloud/_git/app",
            "https://fabrikam.visualstudio.com/DefaultCollection/Fiber%20Cloud/_git/app",
            "fabrikam@vs-ssh.visualstudio.com:v3/fabrikam/Fiber%20Cloud/app",
            "https://dev.azure.com/Fabrikam/fiber%20cloud/_git/App",
        ] {
            browser.update(cx, |browser, _| {
                browser.local = HashMap::from([(repository_key(url).unwrap(), local.clone())]);
                assert_eq!(
                    browser.pull_path(&browser.pulls()[0]),
                    Some(&local),
                    "{url}"
                );
            });
        }
        // Another project's repository of the same name is not it.
        browser.update(cx, |browser, _| {
            let other = "https://dev.azure.com/fabrikam/Other/_git/app";
            browser.local = HashMap::from([(repository_key(other).unwrap(), local.clone())]);
            assert_eq!(browser.pull_path(&browser.pulls()[0]), None);
        });
    }

    struct Scopes(Mutex<Vec<String>>);

    impl HttpClient for Scopes {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.0.lock().unwrap().push(request.url.clone());
            let body = if request.url.contains("/user/orgs") {
                r#"[{"login":"analytical"}]"#.to_owned()
            } else if request.url.contains("/search/") {
                format!(
                    r#"{{"total_count":1,"items":[{}]}}"#,
                    repo("gitui-org/gitui")
                )
            } else if request.url.contains("/user/starred") {
                format!("[{}]", repo("rust-lang/rust"))
            } else {
                format!("[{}]", repo("ada/engine"))
            };
            Box::pin(async move {
                Ok(Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
            })
        }
    }

    #[gpui_kit::test]
    fn looks_beyond_the_accounts_own_repositories(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(dir.path()), store);
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitHub,
                        host: "github.com".into(),
                        api_url: "https://api.github.com".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        let client = Arc::new(Scopes(Mutex::new(Vec::new())));
        let shared: Arc<dyn HttpClient> = client.clone();
        let (browser, cx) = cx.add_window_view(|window, cx| {
            RemoteBrowser::new(accounts, shared, Vec::new(), window, cx)
        });
        cx.run_until_parked();
        let names = |browser: &RemoteBrowser| -> Vec<String> {
            browser
                .repositories()
                .iter()
                .map(|r| r.full_name.clone())
                .collect()
        };
        browser.read_with(cx, |browser, _| {
            assert_eq!(browser.organizations(), ["analytical"]);
            assert_eq!(names(browser), ["ada/engine"]);
        });

        browser.update_in(cx, |browser, window, cx| {
            browser.set_scope(RepositoryScope::Starred, window, cx);
        });
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| {
            assert_eq!(browser.scope(), &RepositoryScope::Starred);
            assert_eq!(names(browser), ["rust-lang/rust"]);
        });

        // Searching everywhere waits for a search, then asks the host.
        browser.update_in(cx, |browser, window, cx| {
            browser.set_scope(RepositoryScope::Everywhere, window, cx);
        });
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| assert_eq!(browser.repositories(), []));
        let search = browser.read_with(cx, |browser, _| browser.search.clone());
        search.update_in(cx, |search, window, cx| {
            search.set_value("gitui", window, cx);
        });
        browser.update(cx, RemoteBrowser::reload);
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| {
            assert_eq!(names(browser), ["gitui-org/gitui"]);
        });

        // Picking another account goes back to its own repositories.
        browser.update_in(cx, |browser, window, cx| {
            browser.select_account(0, window, cx);
        });
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| {
            assert_eq!(browser.scope(), &RepositoryScope::Mine);
        });
        let urls = client.0.lock().unwrap().clone();
        assert!(
            urls.iter()
                .any(|url| url.ends_with("/search/repositories?per_page=50&q=gitui")),
            "{urls:?}"
        );
    }
}
