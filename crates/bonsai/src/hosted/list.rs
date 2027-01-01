//! The list of pull requests or issues: reading it a page at a time,
//! filtering it by state, words and who is involved, selecting an item,
//! and drawing the list pane with its rows.

use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

use bonsai_keychain::Secret;
use bonsai_providers::{ItemQuery, ItemState, ProviderKind, StateFilter};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::account_provider,
    list_keys::ListMove,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
        input::{Input, InputEvent, InputState},
        spinner::Spinner,
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

use super::{
    Availability, HostedEvent, HostedKind, HostedView, Item, Target,
    actions::ForkState,
    display::{comment_count, item_color, item_icon, state_icon, when},
    host_name,
    rows::Row,
};

/// A page of the list, and where the next one starts.
type ListPage = (Vec<Item>, Option<String>);

/// Whose pull requests or issues the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Involves {
    #[default]
    Everyone,
    /// Opened by the signed-in account.
    Mine,
    /// Pull requests the signed-in account is asked to review.
    ReviewRequested,
    /// Issues assigned to the signed-in account.
    Assigned,
}

/// Whether `item` belongs in the list under `involves`, for the account
/// `me`.
fn involves_me(item: &Item, me: Option<&str>, involves: Involves) -> bool {
    let Some(me) = me else {
        return involves == Involves::Everyone;
    };
    match involves {
        Involves::Everyone => true,
        Involves::Mine => item.author.username.eq_ignore_ascii_case(me),
        Involves::ReviewRequested => item
            .pull
            .as_ref()
            .is_some_and(|pull| pull.reviewers.iter().any(|r| r.is_person(me))),
        Involves::Assigned => item.assignees.iter().any(|a| a.eq_ignore_ascii_case(me)),
    }
}

/// What the list shows of the loaded items, and the counts its header
/// shows, worked out when the items, whose they are or the query change
/// rather than on every frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ListCache {
    /// The positions in the items of those shown, in order.
    pub(super) shown: Vec<usize>,
    /// Each item's position in the items, by number: the first, should a
    /// page repeat one.
    pub(super) positions: std::collections::HashMap<u64, usize>,
    /// Pull requests waiting on the account's review.
    pub(super) to_review: usize,
    /// Issues assigned to the account.
    pub(super) assigned: usize,
    /// Open items, drafts included.
    pub(super) open: usize,
    /// Whether an item has changed since, so the list and counts may be
    /// out of date. Positions stay right: items keep their numbers.
    pub(super) stale: bool,
}

impl ListCache {
    pub(super) fn new(
        items: &[Item],
        me: Option<&str>,
        involves: Involves,
        matches: impl Fn(&Item) -> bool,
    ) -> Self {
        let mut cache = Self::default();
        for (i, item) in items.iter().enumerate() {
            cache.positions.entry(item.number).or_insert(i);
            if involves_me(item, me, involves) && matches(item) {
                cache.shown.push(i);
            }
            cache.to_review += usize::from(involves_me(item, me, Involves::ReviewRequested));
            cache.assigned += usize::from(involves_me(item, me, Involves::Assigned));
            cache.open += usize::from(matches!(item.state, ItemState::Open | ItemState::Draft));
        }
        cache
    }
}

/// A row of the list of items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ItemRow {
    /// The item with this number.
    Item(u64),
    /// That the filter shows none of the loaded items.
    NothingShown,
    LoadMore,
}

/// How long after a read of the list that failed it is read again, the
/// first time: twice as long after each failure that follows, as what's
/// read every 20 seconds is (see [`super::watch::Watch`]).
const LIST_RETRY: Duration = Duration::from_secs(20);

const FILTERS: [(StateFilter, &str); 3] = [
    (StateFilter::Open, "Open"),
    (StateFilter::Closed, "Closed"),
    (StateFilter::All, "All"),
];

impl HostedView {
    /// The first row of the list on screen, counted from 0, and how many
    /// rows it was last drawn with: the items shown, and Load More.
    #[must_use]
    pub fn list_scroll(&self) -> (usize, usize) {
        (self.item_rows.top(), self.item_rows.len())
    }

    /// How far the first row of the list on screen is scrolled past the
    /// list's top.
    #[cfg(test)]
    pub(crate) fn list_offset(&self) -> f32 {
        self.item_rows.top_offset()
    }

    /// Scrolls the list to `offset` into its row `row`.
    #[cfg(test)]
    pub(crate) fn scroll_list_to(&self, row: usize, offset: f32) {
        self.item_rows.scroll_to(row, offset);
    }

    /// Whether row `row` of the list was laid out within the list's
    /// bounds when it was last drawn.
    #[cfg(test)]
    pub(crate) fn list_shows(&self, row: usize) -> bool {
        self.item_rows.shows(row)
    }

    /// The loaded items the list shows under the current filter.
    #[must_use]
    pub fn shown(&self) -> Vec<&Item> {
        if self.list.stale {
            let me = self.me();
            return self
                .items
                .iter()
                .filter(|item| involves_me(item, me, self.involves))
                .filter(|item| self.matches_filter(item))
                .collect();
        }
        self.list.shown.iter().map(|&i| &self.items[i]).collect()
    }

    /// Shows only the loaded items that match `query` (see
    /// [`matches_query`]), and once typing pauses, searches the host for
    /// more: see [`search`].
    pub fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        let query = query.trim();
        if query == self.query {
            return;
        }
        query.clone_into(&mut self.query);
        self.relist();
        self.search_host(true, cx);
        cx.notify();
    }

    /// Whose items the list shows.
    #[must_use]
    pub fn involves(&self) -> Involves {
        self.involves
    }

    /// The search field, once drawn.
    #[must_use]
    pub fn search_input(&self) -> Option<&Entity<InputState>> {
        self.search.as_ref()
    }

    /// Shows everyone's items, only the account's own, or the pull requests
    /// it is asked to review.
    pub fn set_involves(&mut self, involves: Involves, cx: &mut Context<Self>) {
        self.involves = involves;
        self.relist();
        cx.notify();
    }

    /// Whether the list holds item `number`.
    #[must_use]
    pub fn lists(&self, number: u64) -> bool {
        self.items.iter().any(|item| item.number == number)
    }

    /// Which states the list shows.
    #[must_use]
    pub fn filter(&self) -> StateFilter {
        self.filter
    }

    pub fn set_filter(&mut self, filter: StateFilter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            self.restart_list(cx);
        }
    }

    /// Reads the list again, and the shown item's conversation, files and
    /// commits with it, keeping what shows until the answers are in. Rows
    /// listed stay should it fail, under a line that says why, as when
    /// the list is read again by itself.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.reloads += 1;
        self.forget_code_owners();
        self.refresh(true, cx);
    }

    /// Has `CODEOWNERS` read again when files next load.
    pub(super) fn forget_code_owners(&mut self) {
        self.code_owners_reads += 1;
    }

    /// Reads the list from its start, for another filter or repository:
    /// the rows shown no longer belong.
    pub(super) fn restart_list(&mut self, cx: &mut Context<Self>) {
        if let Some(number) = self.selected {
            self.refresh_readiness(number, cx);
        }
        self.items.clear();
        self.kept_shown = None;
        self.list_stale = None;
        self.relist();
        self.next = None;
        self.fetch(None, cx);
        self.search_host(false, cx);
    }

    /// Reads the next page: of the host search while the filter searches
    /// the host, otherwise of the list.
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.pages_search() {
            self.load_more_found(cx);
        } else if let Some(next) = self.next.take() {
            self.fetch(Some(next), cx);
        }
    }

    /// Selects item `number`. One the list doesn't hold, such as a closed
    /// issue under Open, has the list show every state to find it.
    pub fn select(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.selected != Some(number) {
            // A thread of the one left isn't jumped to on coming back.
            self.drop_thread_jump();
        }
        self.selected = Some(number);
        // What was being fetched or made for another pull request stops,
        // and a head that couldn't be fetched is tried once more.
        self.local_head_selected(number);
        // A merge waiting for the host goes only while nothing else was
        // selected meanwhile.
        self.merge_when_ready = None;
        // A Check Out waiting on another pull request's fork is dropped.
        if self
            .check_out_waiting
            .is_some_and(|(waiting, _)| waiting != number)
        {
            self.check_out_waiting = None;
        }
        // Selected otherwise than by a held key: read as it shows.
        self.list_keys.settled();
        self.readiness.remove(&number);
        self.reviewer_states.remove(&number);
        if self.dismissing.as_ref().is_some_and(|d| d.number != number) {
            self.dismissing = None;
        }
        let listed = self.items.iter().any(|item| item.number == number);
        self.seeking = (!listed).then_some(number);
        if !listed && !self.loading {
            self.seek(cx);
        }
        cx.notify();
    }

    /// Moves the selection through the rows shown, as a key in the list
    /// asks; its row scrolls into view as the list next draws. While the
    /// key is `held` the items passed aren't read from the host: only the
    /// one the selection rests on.
    pub(crate) fn move_selection(&mut self, to: ListMove, held: bool, cx: &mut Context<Self>) {
        if self.list.stale {
            self.relist();
        }
        let current = self.selected.and_then(|number| {
            self.list
                .shown
                .iter()
                .position(|&i| self.items[i].number == number)
        });
        let Some(number) = to
            .from(current, self.list.shown.len())
            .and_then(|at| self.list.shown.get(at))
            .and_then(|&i| self.items.get(i))
            .map(|item| item.number)
        else {
            return;
        };
        if self.selected == Some(number) {
            return;
        }
        self.select(number, cx);
        if held {
            self.list_keys.settle(cx, |this, cx| {
                this.list_keys.settled();
                cx.notify();
            });
        }
    }

    /// Whether the keyboard is on the list.
    pub(crate) fn list_focused(&self, window: &Window) -> bool {
        self.list_keys.is_focused(window)
    }

    /// Gives the list the keyboard, so the arrow keys move through it.
    pub fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_keys.focus(window, cx);
    }

    /// Shows a pull request or issue just opened from here: selected, and
    /// listed first at once, then the list is read again. The filter
    /// stays as it is where it lists open ones; Closed gives way to Open.
    /// (Selecting it by number, before the host's list holds it, widened
    /// the filter to All, as for a closed issue looked for under Open.)
    /// The search and who items involve give way, so it is listed.
    pub fn show_created(&mut self, item: Item, cx: &mut Context<Self>) {
        let number = item.number;
        if !self.query.is_empty() {
            self.query.clear();
            self.search_cleared = true;
        }
        self.involves = Involves::Everyone;
        if self.filter == StateFilter::Closed {
            self.filter = StateFilter::Open;
            self.items.clear();
            self.kept_shown = None;
            self.list_stale = None;
            self.next = None;
        }
        if !self.lists(number) {
            self.items.insert(0, item);
        }
        self.relist();
        self.selected = Some(number);
        self.seeking = None;
        self.readiness.remove(&number);
        self.reviewer_states.remove(&number);
        self.reload(cx);
        cx.notify();
    }

    /// Widens the list to every state when the item being looked for
    /// isn't in it.
    fn seek(&mut self, cx: &mut Context<Self>) {
        let Some(number) = self.seeking else {
            return;
        };
        if self.items.iter().any(|item| item.number == number) || self.filter == StateFilter::All {
            self.seeking = None;
        } else {
            self.set_filter(StateFilter::All, cx);
        }
    }

    /// Puts the keyboard in the filter box, its text selected.
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ensure_search(window, cx);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    fn ensure_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let hint = search_hint(self.kind, self.provider_kind());
        if let Some(search) = &self.search {
            if std::mem::take(&mut self.search_cleared) {
                search.update(cx, |search, cx| search.set_value("", window, cx));
            }
            // The host is known only once the account is.
            if self.search_hint != hint {
                self.search_hint = hint;
                search.update(cx, |search, cx| search.set_placeholder(hint, window, cx));
            }
            return search.clone();
        }
        self.search_hint = hint;
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = search.read(cx).value().to_string();
                this.set_query(&text, cx);
            }
        })
        .detach();
        self.search = Some(search.clone());
        search
    }

    pub(super) fn fetch(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        self.fetch_page(cursor, false, false, cx);
    }

    /// Reads a page of the list. The first page `replace`s the rows listed,
    /// once it's in; `quiet` keeps them, rather than an error, should it
    /// fail, and keeps what shows meanwhile, an error included, until the
    /// answer is in.
    pub(super) fn fetch_page(
        &mut self,
        cursor: Option<String>,
        replace: bool,
        quiet: bool,
        cx: &mut Context<Self>,
    ) {
        let first = cursor.is_none();
        self.generation += 1;
        let generation = self.generation;
        if !quiet {
            self.error = None;
            self.sign_in_expired = false;
        }
        let Availability::Ready(target) = self.availability.clone() else {
            self.loading = false;
            self.error = None;
            self.sign_in_expired = false;
            cx.notify();
            return;
        };
        // The view's first list is the page the branch badges, or the
        // commit composer, just read.
        if first
            && !replace
            && self.listed_at.is_none()
            && let Some((page, read_at)) = self.shared_page(&target, cx)
        {
            self.loading = false;
            self.page_read(first, replace, quiet, Ok(page), read_at, cx);
            return;
        }
        let token = match self.accounts().token(&target.connected) {
            Some(token) => token,
            None if crate::http::replaying() => Secret::new(""),
            None => {
                self.loading = false;
                self.list_stale = None;
                self.error = Some("This account has no token. Sign in again in Accounts.".into());
                self.sign_in_expired = true;
                cx.notify();
                return;
            }
        };
        self.loading = true;
        let api = target.connected.api_token(&token);
        let provider = account_provider(&target.connected.account, self.env.client.clone());
        let query = ItemQuery {
            state: self.filter,
            cursor,
            search: None,
        };
        let kind = self.kind;
        self.tasks.push(cx.spawn(async move |this, cx| {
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
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                this.page_read(first, replace, quiet, result, Instant::now(), cx);
            });
        }));
        cx.notify();
    }

    /// Reads the list again in `after`, when the wait after a read that
    /// failed is over, if it still shows and still couldn't be read:
    /// later each time, not before a host that limits requests says to,
    /// and not once the window has long been behind others (see
    /// [`super::watch::Watch`]).
    pub(super) fn retry_list(&mut self, after: Duration, cx: &mut Context<Self>) {
        self.list_retry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let _ = this.update(cx, |this, cx| {
                this.list_retry = None;
                if !this.shown {
                    return;
                }
                // A read is out, such as a later page: waits for it, as
                // it may say nothing of the first.
                if this.loading {
                    this.retry_list(after, cx);
                    return;
                }
                // Long behind other windows: read as it comes back.
                if this.list_watch.due(after) {
                    this.read_unread_list(cx);
                }
            });
        }));
    }

    /// Reads a list that couldn't be read, or couldn't be read again, now:
    /// keeping what shows (the rows, or why there are none) until the
    /// answer is in, and the rows, with why they weren't updated, should
    /// it fail again.
    pub(super) fn read_unread_list(&mut self, cx: &mut Context<Self>) {
        if self.error.is_some() || self.list_stale.is_some() {
            self.refresh(true, cx);
        }
    }

    /// Has the list's next page be `next`, as though the first page read
    /// had said so: for a test that reads a later page while the first
    /// couldn't be read again, which reading the first page again
    /// otherwise rules out.
    #[cfg(test)]
    pub(crate) fn set_next_page(&mut self, next: String) {
        self.next = Some(next);
    }

    /// Why the rows listed couldn't be read again, when they couldn't:
    /// they stay, as they were last read.
    #[must_use]
    pub fn list_stale(&self) -> Option<&str> {
        self.list_stale.as_deref()
    }

    /// The first page of the open pull requests as the branch badges read
    /// it, or of the open issues as the commit composer read it, under a
    /// minute ago for this repository and account, and when.
    fn shared_page(&self, target: &Target, cx: &Context<Self>) -> Option<(ListPage, Instant)> {
        if self.filter != StateFilter::Open {
            return None;
        }
        let account = crate::global_inbox::feed_key(&target.connected);
        match self.kind {
            HostedKind::PullRequests => {
                let (page, read_at) = self
                    .branch_pull
                    .as_ref()?
                    .read(cx)
                    .open_pulls(&target.full_name, &account)?;
                let items = page.items.iter().cloned().map(Item::from).collect();
                Some(((items, page.next.clone()), read_at))
            }
            HostedKind::Issues => {
                let (page, read_at) = self
                    .changes
                    .as_ref()?
                    .read(cx)
                    .composer()?
                    .read(cx)
                    .open_issues(&target.full_name, &account)?;
                let items = page.items.iter().cloned().map(Item::from).collect();
                Some(((items, page.next.clone()), read_at))
            }
        }
    }

    /// A page of the list is in, or failed, as the host had it at
    /// `read_at`.
    fn page_read(
        &mut self,
        first: bool,
        replace: bool,
        quiet: bool,
        result: Result<ListPage, bonsai_providers::Error>,
        read_at: Instant,
        cx: &mut Context<Self>,
    ) {
        if first {
            self.listed(read_at);
        }
        // A read that failed is tried again by itself where that can
        // help (the network's or the host's trouble, a rate limit): later
        // each time, and not before the host says to. Not a sign-in that
        // expired, which is read again as soon as it's mended.
        // A later page that comes in says nothing of the first: the wait
        // for that, and the line over the rows, stay as they are.
        let later = !first && result.is_ok();
        let again = if let Err(error) = &result {
            let at = cx.background_executor().now();
            self.list_watch
                .failed(error, LIST_RETRY, super::watch::epoch_now(), at)
        } else {
            if first {
                self.list_watch.succeeded();
            }
            false
        };
        if !later {
            self.list_retry = None;
            // Said again below, if this read failed quietly too.
            self.list_stale = None;
        }
        // What was kept while this was read is said again below, if it
        // still holds.
        self.error = None;
        self.sign_in_expired = false;
        match result {
            Ok((items, next)) => {
                // A later page, or a newer first one, holds the item kept
                // listed: its row there takes over.
                if let Some(kept) = self.kept_shown
                    && items.iter().any(|item| item.number == kept)
                {
                    self.items.retain(|item| item.number != kept);
                    self.kept_shown = None;
                }
                let shown = if replace {
                    let shown = self.selected.and_then(|n| self.item(n).cloned());
                    self.keep_only_found();
                    self.kept_shown = None;
                    shown
                } else {
                    None
                };
                self.add_listed(items);
                // The item shown stays listed when the first page no
                // longer holds it (it was on a later page, or was
                // closed), so its detail and what is being written there
                // don't vanish.
                if let Some(shown) = shown
                    && !self.items.iter().any(|item| item.number == shown.number)
                {
                    self.kept_shown = Some(shown.number);
                    self.add_listed(vec![shown]);
                }
                self.relist();
                self.next = next;
                if self.selected.is_none() {
                    self.selected = self.items.first().map(|item| item.number);
                }
                self.seek(cx);
            }
            Err(bonsai_providers::Error::NotFound) if self.kind == HostedKind::Issues => {
                self.error = Some("This repository has no issue tracker.".into());
            }
            // The rows stay as they were, under a line that says they
            // weren't updated and why. A sign-in that expired is said in
            // their place, with what to do about it.
            Err(error)
                if quiet
                    && !self.items.is_empty()
                    && !matches!(error, bonsai_providers::Error::Unauthorized(_)) =>
            {
                self.list_stale = Some(error.to_string().into());
            }
            Err(error) => {
                self.sign_in_expired = matches!(error, bonsai_providers::Error::Unauthorized(_));
                self.error = Some(error.to_string().into());
            }
        }
        // A later page in while the first's wait was lost: the line over
        // the rows mustn't stay for good.
        let lost = later
            && self.list_stale.is_some()
            && self.list_retry.is_none()
            && self.list_watch.retrying();
        if (again || lost) && self.shown && (self.error.is_some() || self.list_stale.is_some()) {
            let wait = self.list_watch.wait(LIST_RETRY);
            self.retry_list(wait, cx);
        }
        cx.notify();
    }

    /// One row of the list, built as the list lays out the rows on
    /// screen: `view` is this view, for the click.
    fn render_row(&self, view: &Entity<Self>, item: &Item, cx: &App) -> AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let selected = self.selected == Some(item.number);
        let number = item.number;
        let color = item_color(item, cx);
        let unsent = self.has_unsent(number);
        let mut meta = format!(
            "#{} · {} · {}",
            item.number,
            item.author.name(),
            when(&item.updated_at)
        );
        if let Some(comments) = item.comments.filter(|n| *n > 0) {
            let _ = write!(meta, " · {}", comment_count(comments));
        }
        if let Some(milestone) = &item.milestone {
            let _ = write!(meta, " · {}", milestone.title);
        }
        div()
            .id(("hosted.row", item.number))
            .debug_selector(move || format!("hosted.row.{number}"))
            // A row of the list is as wide as the pane, not its text.
            .w_full()
            .flex()
            .items_start()
            .gap(px(10.))
            .px(px(12.))
            .py(px(8.))
            .cursor_pointer()
            .border_b_1()
            .border_color(c.border)
            .when(selected, |this| this.bg(c.accent))
            .when(!selected, |this| {
                this.hover(|this| this.bg(c.accent.opacity(0.5)))
            })
            .on_click({
                let view = view.clone();
                move |_, _, cx| view.update(cx, |this, cx| this.select(number, cx))
            })
            .child(
                div().pt(px(2.)).child(
                    lucide(item_icon(self.kind, item))
                        .size(px(16.))
                        .text_color(color),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_sm().truncate().child(item.title.clone()))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(c.muted_foreground)
                            .child(meta),
                    )
                    // A host search's result has its branches once opened.
                    .when_some(
                        item.pull.as_ref().filter(|pull| !pull.head.is_empty()),
                        |this, pull| {
                            this.child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .font_family(theme.fonts.mono.clone())
                                    .text_color(c.muted_foreground)
                                    .child(format!("{} → {}", pull.head, pull.base)),
                            )
                        },
                    ),
            )
            .when(unsent, |this| {
                this.child(
                    div()
                        .pt(px(2.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(
                            lucide(LucideIcon::PencilLine)
                                .size(px(13.))
                                .text_color(c.muted_foreground),
                        )
                        .child("Draft"),
                )
            })
            .into_any_element()
    }

    fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let noun = self.kind.noun();
        let sign_in = self.sign_in_expired;
        let (icon, title, description, accounts): (_, SharedString, SharedString, bool) =
            match &self.availability {
                Availability::NoRemote => (
                    LucideIcon::Cloud,
                    format!("No {noun} here").into(),
                    "This repository has no remote on GitHub, GitLab, Bitbucket, Gitea or Azure DevOps.".into(),
                    false,
                ),
                Availability::NoAccount(host) => (
                    LucideIcon::UserRound,
                    format!("Connect {} to see {noun}", host_name(host)).into(),
                    format!(
                        "Sign in once and Bonsai shows this repository's {noun}, with reviews, checks and merging, right here."
                    )
                    .into(),
                    true,
                ),
                Availability::Ready(_) => {
                    if let Some(error) = &self.error {
                        (
                            LucideIcon::TriangleExclamationPoint,
                            format!("Bonsai could not load the {noun}").into(),
                            error.clone(),
                            sign_in,
                        )
                    } else if self.items.is_empty() && !self.loading {
                        (
                            state_icon(self.kind, ItemState::Open),
                            format!("No {noun}").into(),
                            match self.filter {
                                StateFilter::Open => format!("There are no open {noun}."),
                                StateFilter::Closed => format!("There are no closed {noun}."),
                                StateFilter::All => format!("This repository has no {noun} yet."),
                            }
                            .into(),
                            false,
                        )
                    } else {
                        return None;
                    }
                }
            };
        let theme = UiTheme::read(cx);
        let host = match &self.availability {
            Availability::NoAccount(host) => Some(host_name(host)),
            _ => None,
        };
        Some(
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(14.))
                        .child(
                            Empty::new().w_full().max_w(px(380.)).header(
                                EmptyHeader::new()
                                    .media(
                                        EmptyMedia::new()
                                            .with_variant(EmptyMediaVariant::Icon)
                                            .child(
                                                lucide(icon)
                                                    .size(px(16.))
                                                    .text_color(theme.colors.primary),
                                            ),
                                    )
                                    .title(EmptyTitle::new().child(title))
                                    .description(EmptyDescription::new().child(description)),
                            ),
                        )
                        .when(accounts, |this| {
                            this.child(
                                Button::new("hosted.accounts")
                                    .variant(ButtonVariant::Default)
                                    .label(if sign_in {
                                        "Sign In Again…".to_owned()
                                    } else {
                                        format!(
                                            "Connect {}…",
                                            host.unwrap_or_else(|| "an account".into())
                                        )
                                    })
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(HostedEvent::ManageAccounts);
                                    })),
                            )
                        }),
                )
                .into_any_element(),
        )
    }
}

impl Render for HostedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.list.stale {
            self.relist();
        }
        // An item a held arrow key is passing isn't read: see `list_keys`.
        if !self.list_keys.settling() {
            self.load_conversation(cx);
        }
        self.update_reviewers_menu(cx);
        self.update_reviewer_menus(cx);
        self.update_assignees_menu(cx);
        self.update_milestone_menu(cx);
        self.update_base_menu(cx);
        self.ensure_composer(window, cx);
        self.watch_keys(window, cx);
        self.swap_unsent(window, cx);
        self.swap_summary(window, cx);
        let search = self.ensure_search(window, cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let selected = FILTERS
            .iter()
            .position(|(f, _)| *f == self.filter)
            .map(|i| SharedString::from(i.to_string()));
        let mut filter = ToggleGroup::new("hosted.filter")
            .aria_label("Which to show")
            .segmented(true)
            .value(selected);
        for (i, (_, label)) in FILTERS.iter().enumerate() {
            filter = filter.item(
                ToggleGroupItem::new(
                    SharedString::from(format!("hosted.filter.{i}")),
                    i.to_string(),
                )
                .aria_label(*label)
                .child(div().text_xs().child(*label)),
            );
        }
        let view = cx.entity();
        let filter = filter.on_change(move |next, _, cx| {
            if let Some((state, _)) = next
                .first()
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| FILTERS.get(i))
            {
                view.update(cx, |this, cx| this.set_filter(*state, cx));
            }
        });
        let mut involves_options = vec![(Involves::Everyone, "Everyone".to_owned())];
        involves_options.push((
            Involves::Mine,
            match self.kind {
                HostedKind::PullRequests => "Mine".to_owned(),
                HostedKind::Issues => "Opened by Me".to_owned(),
            },
        ));
        // Without reviewers in the list there is nothing to filter by.
        let lists_reviewers = !self
            .session()
            .is_ok_and(|(_, _, provider)| !provider.lists_reviewers());
        if self.kind == HostedKind::PullRequests {
            if lists_reviewers {
                let waiting = self.list.to_review;
                involves_options.push((
                    Involves::ReviewRequested,
                    if waiting > 0 {
                        format!("To Review · {waiting}")
                    } else {
                        "To Review".to_owned()
                    },
                ));
            }
        } else {
            let assigned = self.list.assigned;
            involves_options.push((
                Involves::Assigned,
                if assigned > 0 {
                    format!("Assigned to Me · {assigned}")
                } else {
                    "Assigned to Me".to_owned()
                },
            ));
        }
        let selected = involves_options
            .iter()
            .position(|(i, _)| *i == self.involves)
            .map(|i| SharedString::from(i.to_string()));
        let mut involves = ToggleGroup::new("hosted.involves")
            .aria_label("Whose to show")
            .segmented(true)
            .value(selected);
        for (i, (_, label)) in involves_options.iter().enumerate() {
            involves = involves.item(
                ToggleGroupItem::new(
                    SharedString::from(format!("hosted.involves.{i}")),
                    i.to_string(),
                )
                .aria_label(label.clone())
                .child(div().text_xs().child(label.clone())),
            );
        }
        let values: Vec<Involves> = involves_options.iter().map(|(i, _)| *i).collect();
        let view = cx.entity();
        let involves = involves.on_change(move |next, _, cx| {
            if let Some(involves) = next
                .first()
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| values.get(i).copied())
            {
                view.update(cx, |this, cx| this.set_involves(involves, cx));
            }
        });
        let ready = matches!(self.availability, Availability::Ready(_));
        let can_fork = self.kind == HostedKind::PullRequests && self.can_fork(cx);
        let forking = self.fork == ForkState::Forking;
        let fork_notice = self
            .fork_notice()
            .map(|(ok, text)| (ok, text.clone()))
            .filter(|_| self.kind == HostedKind::PullRequests);
        let title = match self.kind {
            HostedKind::PullRequests => "Pull requests",
            HostedKind::Issues => "Issues",
        };
        let open = self.list.open;
        let header = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(12.))
            .py(px(10.))
            .border_b_1()
            .border_color(c.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .when(ready && open > 0, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child(format!("· {open} open")),
                                )
                            }),
                    )
                    .when(self.loading, |this| {
                        this.child(Spinner::new("hosted.loading"))
                    })
                    .when(can_fork, |this| {
                        this.child(
                            Button::new("hosted.fork")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::GitFork)
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                )
                                .label(if forking { "Forking…" } else { "Fork" })
                                .disabled(forking)
                                .on_click(cx.listener(|this, _, _, cx| this.fork(cx))),
                        )
                    })
                    .when(
                        ready && (self.kind == HostedKind::PullRequests || self.has_issues()),
                        |this| {
                            let kind = self.kind;
                            this.child(
                                Button::new("hosted.create")
                                    .variant(ButtonVariant::Outline)
                                    .size(ButtonSize::Sm)
                                    .child(
                                        lucide(match kind {
                                            HostedKind::PullRequests => {
                                                LucideIcon::GitPullRequestCreate
                                            }
                                            HostedKind::Issues => LucideIcon::CirclePlus,
                                        })
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                    )
                                    .label(match kind {
                                        HostedKind::PullRequests => "New Pull Request",
                                        HostedKind::Issues => "New Issue",
                                    })
                                    .aria_label(match kind {
                                        HostedKind::PullRequests => "New Pull Request",
                                        HostedKind::Issues => "New Issue",
                                    })
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(match kind {
                                            HostedKind::PullRequests => {
                                                HostedEvent::CreatePullRequest
                                            }
                                            HostedKind::Issues => HostedEvent::CreateIssue,
                                        });
                                    })),
                            )
                        },
                    )
                    .child(
                        Button::new("hosted.reload")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::IconSm)
                            .child(
                                lucide(LucideIcon::RefreshCw)
                                    .size(px(14.))
                                    .text_color(c.foreground),
                            )
                            .aria_label("Reload")
                            .disabled(!ready || self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .when_some(fork_notice, |this, (ok, text)| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(if ok {
                            c.muted_foreground
                        } else {
                            c.destructive
                        })
                        .child(text),
                )
            })
            // Which and whose on one line, so the list starts higher.
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(filter)
                    .child(involves),
            )
            .child(Input::new(&search).aria_label("Filter"))
            .children(self.render_search_note(cx));
        let status = self.render_status(cx);
        // Only the rows on screen are built: the list may hold thousands.
        let nothing_shown = (self.list.shown.is_empty() && !self.items.is_empty()).then_some(
            match (self.involves, self.kind) {
                _ if !self.query.is_empty() => "Nothing loaded matches the filter.",
                (Involves::ReviewRequested, _) => "No one is waiting on your review here.",
                (Involves::Assigned, _) => "None of these are assigned to you.",
                (_, HostedKind::PullRequests) => "None of these are yours.",
                (_, HostedKind::Issues) => "You didn't open any of these.",
            },
        );
        // Each row is its item's by number, so the list stays where it's
        // scrolled to as a read brings other items above.
        let mut rows: Vec<Row<ItemRow>> = self
            .list
            .shown
            .iter()
            .map(|&i| {
                let number = self.items[i].number;
                Row::new(ItemRow::Item(number), ("item", number))
            })
            .collect();
        // What follows the items: that none are shown, and Load More.
        rows.extend(nothing_shown.map(|_| Row::new(ItemRow::NothingShown, "nothing shown")));
        rows.extend(
            self.can_load_more()
                .then(|| Row::new(ItemRow::LoadMore, "load more")),
        );
        let state = self.item_rows.show((), &rows);
        let rows: Vec<ItemRow> = rows.into_iter().map(|row| row.row).collect();
        // An item selected from elsewhere (a `#12` in a comment, the
        // inbox) may be far down the list: its row scrolls into view,
        // once it is listed. A click is on a row that already shows.
        if self.revealed.get() != self.selected
            && let Some(at) = self
                .selected
                .and_then(|number| rows.iter().position(|row| *row == ItemRow::Item(number)))
        {
            self.item_rows.reveal(at);
            self.revealed.set(self.selected);
        }
        let view = cx.entity();
        let muted = c.muted_foreground;
        let rows = gpui_kit::list(state, move |ix, _, cx| {
            let this = view.read(cx);
            match rows.get(ix) {
                None => div().into_any_element(),
                Some(ItemRow::Item(number)) => this
                    .list
                    .positions
                    .get(number)
                    .and_then(|&i| this.items.get(i))
                    .map_or_else(
                        || div().into_any_element(),
                        |item| this.render_row(&view, item, cx),
                    ),
                Some(ItemRow::NothingShown) => div()
                    .p(px(16.))
                    .text_sm()
                    .text_color(muted)
                    .child(nothing_shown.unwrap_or_default())
                    .into_any_element(),
                Some(ItemRow::LoadMore) => {
                    let view = view.clone();
                    div()
                        .p(px(12.))
                        .child(
                            Button::new("hosted.more")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .label("Load More")
                                .on_click(move |_, _, cx| {
                                    view.update(cx, Self::load_more);
                                }),
                        )
                        .into_any_element()
                }
            }
        })
        .size_full();
        let list = div().id("hosted.list").flex_1().min_h_0().child(rows);
        let listed = !(status.is_some() && (self.items.is_empty() || self.error.is_some()));
        div()
            .size_full()
            .flex()
            .flex_col()
            .when(ready, |this| this.child(header))
            // The rows below are as they were last read.
            .when_some(self.list_stale.clone().filter(|_| listed), |this, why| {
                this.child(super::not_updated("hosted.list.stale", &why, cx))
            })
            // The list's pane takes the keyboard, so ↑ and ↓ move through
            // the rows: see `list_keys`.
            .child(
                self.list_keys
                    .pane(
                        div().flex_1().min_h_0().flex().flex_col(),
                        cx,
                        Self::move_selection,
                    )
                    .child(match status {
                        Some(status) if !listed => status,
                        _ => list.into_any_element(),
                    }),
            )
    }
}

/// Whether `item` matches every word of `query`, ignoring case: `#12`
/// matches a number starting 12, `author:ada`, `label:bug` and
/// `milestone:1.0` match those fields, and any other word matches the title,
/// number, author, labels, milestone or branches.
#[must_use]
pub fn matches_query(item: &Item, query: &str) -> bool {
    let has = |text: &str, word: &str| text.to_lowercase().contains(word);
    query.split_whitespace().all(|word| {
        let word = word.to_lowercase();
        if let Some(number) = word.strip_prefix('#') {
            return item.number.to_string().starts_with(number);
        }
        if let Some(author) = word.strip_prefix("author:") {
            return has(&item.author.username, author) || has(item.author.name(), author);
        }
        if let Some(label) = word
            .strip_prefix("label:")
            .or_else(|| word.strip_prefix("tag:"))
        {
            return item.labels.iter().any(|l| has(&l.name, label));
        }
        if let Some(milestone) = word.strip_prefix("milestone:") {
            return item
                .milestone
                .as_ref()
                .is_some_and(|m| has(&m.title, milestone));
        }
        has(&item.title, &word)
            || item.number.to_string() == word
            || has(&item.author.username, &word)
            || has(item.author.name(), &word)
            || item.labels.iter().any(|l| has(&l.name, &word))
            || item.kinds.iter().any(|k| has(k, &word))
            || item
                .milestone
                .as_ref()
                .is_some_and(|m| has(&m.title, &word))
            || item
                .pull
                .as_ref()
                .is_some_and(|pull| has(&pull.head, &word) || has(&pull.base, &word))
    })
}

/// The search field's placeholder: the filters [`matches_query`] knows, in
/// the host's words. Azure DevOps has tags, not labels or milestones.
pub(super) fn search_hint(kind: HostedKind, provider: Option<ProviderKind>) -> &'static str {
    let azure = provider == Some(ProviderKind::AzureDevOps);
    match (kind, azure) {
        (HostedKind::PullRequests, false) => {
            "Filter by title, #number, author:, label:, milestone: or branch"
        }
        (HostedKind::Issues, false) => "Filter by title, #number, author:, label: or milestone:",
        (HostedKind::PullRequests, true) => "Filter by title, #number, author:, tag: or branch",
        (HostedKind::Issues, true) => "Filter by title, #number, author: or tag:",
    }
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{Label, Milestone, Person};

    use super::*;
    use crate::hosted::PullInfo;

    #[test]
    fn filters_items_by_words_and_fields() {
        let item = Item {
            number: 142,
            title: "Add the Sync bar".into(),
            body: String::new(),
            author: Person {
                username: "grace".into(),
                display_name: Some("Grace Hopper".into()),
                avatar_url: None,
            },
            state: ItemState::Open,
            labels: vec![Label {
                name: "ui".into(),
                color: None,
            }],
            assignees: Vec::new(),
            milestone: Some(Milestone {
                id: 3,
                title: "Spring 1.4".into(),
                due_on: None,
            }),
            comments: None,
            created_at: String::new(),
            updated_at: String::new(),
            web_url: String::new(),
            pull: Some(PullInfo {
                head: "feature/sync".into(),
                head_fork: None,
                head_sha: None,
                base: "main".into(),
                auto_merge: false,
                reviewers: Vec::new(),
            }),
            not_planned: false,
            kinds: Vec::new(),
        };
        for query in [
            "",
            "sync",
            "SYNC bar",
            "#14",
            "142",
            "author:grace",
            "author:hopper",
            "label:UI",
            "tag:ui",
            "milestone:spring",
            "1.4",
            "feature/",
            "hopper sync",
        ] {
            assert!(matches_query(&item, query), "{query:?} matches");
        }
        for query in [
            "#2",
            "14",
            "author:ada",
            "label:bug",
            "milestone:summer",
            "sync crash",
        ] {
            assert!(!matches_query(&item, query), "{query:?} doesn't match");
        }
    }

    fn list_item(number: u64, author: &str, state: ItemState) -> Item {
        Item {
            number,
            title: format!("Item {number}"),
            body: String::new(),
            author: Person {
                username: author.into(),
                display_name: None,
                avatar_url: None,
            },
            state,
            labels: Vec::new(),
            assignees: Vec::new(),
            milestone: None,
            comments: None,
            created_at: String::new(),
            updated_at: String::new(),
            web_url: String::new(),
            pull: None,
            not_planned: false,
            kinds: Vec::new(),
        }
    }

    #[test]
    fn works_out_the_list_when_items_query_or_filter_change() {
        let mut items = vec![
            list_item(3, "ada", ItemState::Open),
            list_item(2, "grace", ItemState::Draft),
            list_item(1, "linus", ItemState::Closed),
        ];
        let list = ListCache::new(&items, Some("ada"), Involves::Everyone, |item| {
            matches_query(item, "")
        });
        assert_eq!(list.shown, [0, 1, 2]);
        assert_eq!((list.open, list.assigned, list.to_review), (2, 0, 0));
        assert_eq!(list.positions[&1], 2);

        let list = ListCache::new(&items, Some("ada"), Involves::Everyone, |item| {
            matches_query(item, "#2")
        });
        assert_eq!(list.shown, [1]);
        let list = ListCache::new(&items, Some("ada"), Involves::Mine, |item| {
            matches_query(item, "")
        });
        assert_eq!(list.shown, [0]);
        let list = ListCache::new(&items, None, Involves::Mine, |item| matches_query(item, ""));
        assert_eq!(list.shown, [] as [usize; 0]);

        items[1].assignees.push("Ada".into());
        items[2].state = ItemState::Open;
        items.push(list_item(9, "ada", ItemState::Merged));
        let list = ListCache::new(&items, Some("ada"), Involves::Assigned, |item| {
            matches_query(item, "")
        });
        assert_eq!(list.shown, [1]);
        assert_eq!((list.open, list.assigned), (3, 1));
        assert_eq!(list.positions[&9], 3);
        let list = ListCache::new(&items, Some("ada"), Involves::Mine, |item| {
            matches_query(item, "item")
        });
        assert_eq!(list.shown, [0, 3]);
    }
}
