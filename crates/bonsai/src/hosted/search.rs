//! Searching the host from the list's filter: the loaded items that match
//! show at once, and once typing pauses the host is asked too, so an old
//! closed pull request turns up without paging. What it finds that wasn't
//! loaded is added after the loaded items, and Load More pages the search.
//! A host that can't search (Azure DevOps pull requests) filters only what
//! is loaded, and says so.

use std::{collections::HashSet, time::Duration};

use bonsai_providers::{ItemKind, ItemQuery, ItemSearch};
use gpui_kit::{
    AnyElement, Context, IntoElement as _, ParentElement as _, SharedString, Styled as _, Task,
    div, px,
};

use super::{Availability, HostedKind, HostedView, Item, host_name, matches_query};
use crate::ui::theme::UiTheme;

/// How long typing must pause before the host is asked. GitHub allows 30
/// searches a minute.
pub(super) const DEBOUNCE: Duration = Duration::from_millis(400);

/// Where the host search stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SearchStatus {
    /// No filter, or one the loaded items answer alone, such as `#12`.
    #[default]
    Idle,
    /// Waiting for typing to pause, or for the host.
    Searching,
    /// How many items the host found that weren't loaded, over every page
    /// read so far.
    Found(usize),
    /// The host can't search these, so only the loaded ones are filtered.
    LoadedOnly,
    Failed(SharedString),
}

#[derive(Default)]
pub(super) struct HostSearch {
    /// What the host is being asked for, while it can be.
    search: Option<ItemSearch>,
    status: SearchStatus,
    /// The items the search added to the list. They matched on the host,
    /// in a description perhaps, so they show whatever the local filter
    /// says, and go when the filter changes.
    found: HashSet<u64>,
    /// How many of them there were, over every page read so far.
    count: usize,
    /// The search's next page.
    next: Option<String>,
    /// Ignores answers to a search that has since been replaced.
    generation: u64,
    task: Option<Task<()>>,
    /// Pull requests whose branches have been asked for.
    completing: HashSet<u64>,
}

impl HostedView {
    #[must_use]
    pub fn search_status(&self) -> &SearchStatus {
        &self.host_search.status
    }

    /// Whether item `number` is on the list because the host search found
    /// it.
    #[must_use]
    pub fn found_on_host(&self, number: u64) -> bool {
        self.host_search.found.contains(&number)
    }

    /// Whether the list shows `item` under the filter.
    pub(super) fn matches_filter(&self, item: &Item) -> bool {
        self.host_search.found.contains(&item.number) || matches_query(item, &self.query)
    }

    /// Starts searching the host for the filter, after typing pauses when
    /// `debounce`, and drops what the last search found.
    pub(super) fn search_host(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let search = &mut self.host_search;
        search.generation += 1;
        search.task = None;
        search.next = None;
        search.count = 0;
        // The selected one stays while it is shown.
        let keep = self.selected.filter(|n| search.found.contains(n));
        // One found again comes without its branches again.
        search.completing.retain(|n| Some(*n) == keep);
        let dropped: Vec<u64> = search
            .found
            .iter()
            .copied()
            .filter(|n| Some(*n) != keep)
            .collect();
        search.found.retain(|n| Some(*n) == keep);
        if !dropped.is_empty() {
            self.items.retain(|item| !dropped.contains(&item.number));
        }
        let parsed = ItemSearch::parse(&self.query);
        let kind = match self.kind {
            HostedKind::PullRequests => ItemKind::PullRequest,
            HostedKind::Issues => ItemKind::Issue,
        };
        // Reads the token only when there is something to ask for.
        let session = parsed.as_ref().and_then(|_| self.session().ok());
        let search = &mut self.host_search;
        match (parsed, session) {
            (Some(parsed), Some((_, _, provider))) if provider.searches_items(kind) => {
                search.search = Some(parsed);
                search.status = SearchStatus::Searching;
                self.fetch_found(None, debounce, cx);
            }
            (Some(_), Some(_)) => {
                search.search = None;
                search.status = SearchStatus::LoadedOnly;
            }
            _ => {
                search.search = None;
                search.status = SearchStatus::Idle;
            }
        }
        self.relist();
        cx.notify();
    }

    /// Asks the host for a page of the search.
    fn fetch_found(&mut self, cursor: Option<String>, debounce: bool, cx: &mut Context<Self>) {
        let Some(search) = self.host_search.search.clone() else {
            return;
        };
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        self.host_search.status = SearchStatus::Searching;
        let generation = self.host_search.generation;
        let kind = self.kind;
        let query = ItemQuery {
            state: self.filter,
            cursor,
            search: Some(search),
        };
        self.host_search.task = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor().timer(DEBOUNCE).await;
            }
            let result = match kind {
                HostedKind::PullRequests => provider
                    .pull_requests(&api, &target.full_name, &query)
                    .await
                    .map(|page| (page.items.into_iter().map(Item::from).collect(), page.next)),
                HostedKind::Issues => provider
                    .issues(&api, &target.full_name, &query)
                    .await
                    .map(|page| (page.items.into_iter().map(Item::from).collect(), page.next)),
            };
            let _ = this.update(cx, |this, cx| {
                if this.host_search.generation != generation {
                    return;
                }
                match result {
                    Ok((items, next)) => this.add_found(items, next),
                    Err(error) => {
                        this.host_search.search = None;
                        this.host_search.status = SearchStatus::Failed(error.to_string().into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Adds what the host found that the list doesn't hold.
    fn add_found(&mut self, items: Vec<Item>, next: Option<String>) {
        let held: HashSet<u64> = self.items.iter().map(|item| item.number).collect();
        for item in items {
            if !held.contains(&item.number) {
                self.host_search.found.insert(item.number);
                self.items.push(item);
                self.host_search.count += 1;
            }
        }
        self.host_search.next = next;
        self.host_search.status = SearchStatus::Found(self.host_search.count);
        self.relist();
        if self.selected.is_none() {
            self.selected = self.list.shown.first().map(|&i| self.items[i].number);
        }
    }

    /// Drops the listed rows, keeping what the search found, for a new
    /// first page of the list to take their place.
    pub(super) fn keep_only_found(&mut self) {
        let found = &self.host_search.found;
        self.items.retain(|item| found.contains(&item.number));
    }

    /// Adds a page of the list before what the search found, leaving out
    /// items it already holds. One the search found becomes the list's own.
    pub(super) fn add_listed(&mut self, page: Vec<Item>) {
        let found = &mut self.host_search.found;
        let split = self
            .items
            .iter()
            .position(|item| found.contains(&item.number))
            .unwrap_or(self.items.len());
        let mut tail = self.items.split_off(split);
        let mut held: HashSet<u64> = self.items.iter().map(|item| item.number).collect();
        for item in page {
            if !held.insert(item.number) {
                continue;
            }
            if found.remove(&item.number) {
                tail.retain(|t| t.number != item.number);
            }
            self.items.push(item);
        }
        self.items.extend(tail);
    }

    /// Whether Load More pages the host search rather than the list.
    pub(super) fn pages_search(&self) -> bool {
        self.host_search.search.is_some()
    }

    /// Whether Load More has another page to read now.
    pub(super) fn can_load_more(&self) -> bool {
        if self.pages_search() {
            self.host_search.next.is_some() && self.host_search.status != SearchStatus::Searching
        } else {
            self.next.is_some() && !self.loading
        }
    }

    /// Reads the search's next page.
    pub(super) fn load_more_found(&mut self, cx: &mut Context<Self>) {
        if let Some(next) = self.host_search.next.take() {
            self.fetch_found(Some(next), false, cx);
            cx.notify();
        }
    }

    /// Reads the selected pull request in full when the search that found
    /// it left out its branches.
    pub(super) fn complete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        let partial = item.pull.as_ref().is_some_and(|pull| pull.head.is_empty());
        if !partial || !self.host_search.completing.insert(number) {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let Ok(pull) = provider.pull_request(&api, &target.full_name, number).await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.host_search.completing.remove(&number);
                if let Some(item) = this.item_mut(number) {
                    *item = Item::from(pull);
                }
                cx.notify();
            });
        }));
    }

    /// The line under the filter that says what the host search is doing.
    pub(super) fn render_search_note(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let Availability::Ready(target) = &self.availability else {
            return None;
        };
        let host = host_name(&target.host);
        let (text, failed): (SharedString, bool) = match &self.host_search.status {
            SearchStatus::Idle => return None,
            SearchStatus::Searching => (format!("Searching {host}…").into(), false),
            SearchStatus::Found(0) => (format!("Nothing more on {host}").into(), false),
            SearchStatus::Found(1) => (format!("Found 1 more on {host}").into(), false),
            SearchStatus::Found(count) => (format!("Found {count} more on {host}").into(), false),
            SearchStatus::LoadedOnly => (
                format!(
                    "Searching loaded items: {host} can't search {}",
                    self.kind.noun()
                )
                .into(),
                false,
            ),
            SearchStatus::Failed(error) => {
                (format!("Couldn't search {host}: {error}").into(), true)
            }
        };
        let c = &UiTheme::read(cx).colors;
        Some(
            div()
                .px(px(2.))
                .text_xs()
                .text_color(if failed {
                    c.destructive
                } else {
                    c.muted_foreground
                })
                .child(text)
                .into_any_element(),
        )
    }
}
