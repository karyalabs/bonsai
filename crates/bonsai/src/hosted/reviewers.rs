//! A pull request's reviewers: who was asked, people or teams, where each
//! review stands, and what can be done about one from its menu: take the
//! request back, ask again after a review, or dismiss an approval or a
//! change request with a message.

use bonsai_providers::{Person, ReviewState, Reviewer, ReviewerStatus};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Rgba, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, px,
};

use super::{HostedView, Item};
use crate::ui::{
    button::{Button, ButtonSize, ButtonVariant, style_button},
    input::{Input, InputEvent, InputState},
    menu::{Menu, MenuItem, MenuState},
    tag::Tag,
    theme::UiTheme,
};

/// Where a pull request's reviews stand, as its host says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewerStates {
    Loading,
    /// `None` from a host that doesn't say: the pull request's own
    /// reviewers stand in, as asked.
    Loaded(Option<Vec<ReviewerStatus>>),
}

/// The teams that can be asked to review, loaded with the people.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Teams {
    Loading,
    Loaded(Vec<Reviewer>),
    Failed(SharedString),
}

/// A review being dismissed: whose, and the message saying why.
pub struct Dismissing {
    pub number: u64,
    pub review_id: String,
    pub who: String,
    pub message: Entity<InputState>,
    pub sending: bool,
}

/// What a reviewer's menu offers, as far as the host allows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ReviewerActions {
    pub remove: bool,
    pub rerequest: bool,
    pub dismiss: bool,
}

impl ReviewerActions {
    pub fn any(self) -> bool {
        self.remove || self.rerequest || self.dismiss
    }
}

/// What can be done about `status` on an open pull request, given what
/// the host `can` do: a request can be taken back while it waits; someone
/// who has reviewed can be asked again; an approval or a change request
/// with an id can be dismissed.
#[must_use]
pub fn reviewer_actions(
    status: &ReviewerStatus,
    open: bool,
    can: ReviewerActions,
) -> ReviewerActions {
    if !open {
        return ReviewerActions::default();
    }
    ReviewerActions {
        remove: can.remove && status.state == ReviewState::Requested,
        rerequest: can.rerequest && status.state.has_reviewed(),
        dismiss: can.dismiss && status.state.is_verdict() && status.review_id.is_some(),
    }
}

/// The reviewers to show for `item`: the host's account of each, less
/// the author's own comments, or failing that the ones asked.
#[must_use]
pub fn shown_reviewers(item: &Item, states: Option<&ReviewerStates>) -> Vec<ReviewerStatus> {
    match states {
        Some(ReviewerStates::Loaded(Some(states))) => states
            .iter()
            .filter(|s| !s.reviewer.is_person(&item.author.username))
            .cloned()
            .collect(),
        _ => item.pull.as_ref().map_or_default(|pull| {
            pull.reviewers
                .iter()
                .cloned()
                .map(ReviewerStatus::requested)
                .collect()
        }),
    }
}

/// A state's color in the reviewers row.
fn state_color(state: ReviewState, theme: &UiTheme) -> Rgba {
    let c = &theme.colors;
    match state {
        ReviewState::Approved => c.success,
        ReviewState::ChangesRequested => c.destructive,
        ReviewState::Requested => c.warning,
        ReviewState::Commented => c.info,
        ReviewState::Dismissed | ReviewState::Declined => c.muted_foreground,
    }
}

impl HostedView {
    /// Reads where the selected pull request's reviews stand, the first
    /// time it's shown.
    pub(super) fn load_reviewer_states(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        if item.pull.is_none() {
            return;
        }
        let number = item.number;
        // The wait after a read that failed ended while another pull
        // request showed: read now.
        let now = cx.background_executor().now();
        let due = self.reviewer_retries.take_due(number, now);
        if self.reviewer_states.contains_key(&number) && !due {
            return;
        }
        self.reviewer_states
            .entry(number)
            .or_insert(ReviewerStates::Loading);
        self.fetch_reviewer_states(number, cx);
    }

    /// Asks the host again, keeping what it said until it answers.
    pub(super) fn fetch_reviewer_states(&mut self, number: u64, cx: &mut Context<Self>) {
        let Ok((target, api, provider)) = self.session() else {
            self.reviewer_states
                .insert(number, ReviewerStates::Loaded(None));
            return;
        };
        let read = {
            let reads = self.reviewer_reads.entry(number).or_default();
            *reads += 1;
            *reads
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .reviewer_states(&api, &target.full_name, number)
                .await;
            let _ = this.update(cx, |this, cx| {
                // Asked again since: that answer is the one to take.
                if this.reviewer_reads.get(&number) != Some(&read) {
                    return;
                }
                let states = match result {
                    Ok(states) => {
                        this.reviewer_retries.succeeded(number);
                        states
                    }
                    Err(error) => {
                        // Read again by itself when that may work, as
                        // the list, the checks and the line comments
                        // are. Before, reviews that failed to load were
                        // never asked for again: the reviewers showed as
                        // asked, as if nobody had reviewed.
                        let again = this.part_failed(
                            |this| &mut this.reviewer_retries,
                            number,
                            &error,
                            Self::fetch_reviewer_states,
                            cx,
                        );
                        if !again {
                            // A host that won't say isn't one that
                            // couldn't: nothing is out of date.
                            this.reviewer_retries.succeeded(number);
                        }
                        // What was shown stays. Before, a failed read
                        // went back to the reviewers as asked.
                        if matches!(
                            this.reviewer_states.get(&number),
                            Some(ReviewerStates::Loaded(_))
                        ) {
                            cx.notify();
                            return;
                        }
                        // Until it is read, the reviewers as asked.
                        None
                    }
                };
                this.reviewer_states
                    .insert(number, ReviewerStates::Loaded(states));
                cx.notify();
            });
        }));
    }

    /// The reviewers the selected pull request's row shows, each with
    /// where their review stands.
    #[must_use]
    pub fn shown_reviewers(&self, item: &Item) -> Vec<ReviewerStatus> {
        shown_reviewers(item, self.reviewer_states.get(&item.number))
    }

    /// Everyone the reviewers row shows for `item`: asked, or reviewed.
    #[must_use]
    pub fn asked_reviewers(&self, item: &Item) -> Vec<Reviewer> {
        self.shown_reviewers(item)
            .into_iter()
            .map(|s| s.reviewer)
            .collect()
    }

    /// Why where pull request `number`'s reviews stand is as last read
    /// (or, never read, as the pull request lists its reviewers), when
    /// reading it failed and is tried again.
    #[must_use]
    pub fn reviewers_stale(&self, number: u64) -> Option<&str> {
        self.reviewer_retries.stale(number)
    }

    /// Where pull request `number`'s reviews stand, once read.
    #[must_use]
    pub fn reviewer_states(&self, number: u64) -> Option<&ReviewerStates> {
        self.reviewer_states.get(&number)
    }

    /// The teams that can be asked to review, once read.
    #[must_use]
    pub fn teams(&self) -> Option<&Teams> {
        self.teams.as_ref()
    }

    /// Reads the teams that can review, once for the repository, where
    /// the host asks teams; a read that failed is tried again.
    pub(super) fn load_teams(&mut self, cx: &mut Context<Self>) {
        if matches!(self.teams, Some(Teams::Loading | Teams::Loaded(_)))
            || self.selected().is_none_or(|item| item.pull.is_none())
        {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        if !provider.can_request_team_reviews() {
            return;
        }
        self.teams = Some(Teams::Loading);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.reviewer_teams(&api, &target.full_name).await;
            let _ = this.update(cx, |this, cx| {
                if this.target() != Some(&target) {
                    return;
                }
                this.teams = Some(match result {
                    Ok(teams) => Teams::Loaded(teams),
                    Err(error) => Teams::Failed(error.to_string().into()),
                });
                this.reviewers_menu_for = None;
                cx.notify();
            });
        }));
        // The menu says they're loading.
        self.reviewers_menu_for = None;
        cx.notify();
    }

    /// The teams that can still be asked to review `item`.
    #[must_use]
    pub fn team_choices(&self, item: &Item) -> Vec<Reviewer> {
        let Some(Teams::Loaded(teams)) = &self.teams else {
            return Vec::new();
        };
        // The row's reviewers, as for people: a list of pull requests
        // can leave the teams asked out (Gitea before 1.23).
        let asked = self.asked_reviewers(item);
        teams
            .iter()
            .filter(|team| !asked.iter().any(|a| a.same_as(team)))
            .cloned()
            .collect()
    }

    /// The menu entries that ask a team to review, after the people.
    pub(super) fn team_items(
        &self,
        item: &Item,
        this: &gpui_kit::WeakEntity<Self>,
    ) -> Vec<MenuItem> {
        let note = match &self.teams {
            None => return Vec::new(),
            Some(Teams::Loading) => Some("Loading teams…".to_owned()),
            Some(Teams::Failed(error)) => Some(format!("Couldn't load teams: {error}")),
            Some(Teams::Loaded(_)) => None,
        };
        let mut items = vec![
            MenuItem::separator(),
            MenuItem::label("hosted.reviewers.teams", "Teams"),
        ];
        if let Some(note) = note {
            items.push(MenuItem::label("hosted.reviewers.teams-note", note));
            return items;
        }
        let choices = self.team_choices(item);
        if choices.is_empty() {
            items.push(MenuItem::label(
                "hosted.reviewers.no-teams",
                "No teams with access to this repository.",
            ));
        }
        for (index, team) in choices.into_iter().enumerate() {
            let this = this.clone();
            let entry = MenuItem::new(("hosted.reviewer.team", index), team.name().to_owned())
                .icon(LucideIcon::Users);
            let entry = if team.key() == team.name() {
                entry
            } else {
                entry.description(team.key().to_owned())
            };
            items.push(entry.on_click(move |_, _, cx| {
                let _ = this.update(cx, |this, cx| this.request_review(&team, cx));
            }));
        }
        items
    }

    /// Builds each shown reviewer's menu when the reviewers, or what the
    /// host can do, change.
    pub(super) fn update_reviewer_menus(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().filter(|item| item.pull.is_some()).cloned() else {
            return;
        };
        let shown = shown_reviewers(&item, self.reviewer_states.get(&item.number));
        let can = self
            .session()
            .map_or_default(|(_, _, provider)| ReviewerActions {
                remove: provider.can_remove_reviewers(),
                rerequest: provider.can_rerequest_reviews(),
                dismiss: provider.can_dismiss_reviews(),
            });
        let open = item.state.is_open();
        let actions: Vec<ReviewerActions> = shown
            .iter()
            .map(|s| reviewer_actions(s, open, can))
            .collect();
        let key = (item.number, shown.clone(), actions.clone());
        if self.reviewer_menus_for.as_ref() == Some(&key) {
            return;
        }
        self.reviewer_menus_for = Some(key);
        let this = cx.entity().downgrade();
        let mut menus = Vec::new();
        for (status, actions) in shown.into_iter().zip(actions) {
            if !actions.any() {
                continue;
            }
            let mut items = vec![MenuItem::label(
                "hosted.reviewer-menu.heading",
                format!("{} · {}", status.name(), status.state.describe()),
            )];
            if actions.rerequest {
                let this = this.clone();
                let reviewer = status.reviewer.clone();
                items.push(
                    MenuItem::new("hosted.reviewer-menu.rerequest", "Re-request Review")
                        .icon(LucideIcon::RefreshCw)
                        .on_click(move |_, _, cx| {
                            let _ =
                                this.update(cx, |this, cx| this.rerequest_review(&reviewer, cx));
                        }),
                );
            }
            if actions.dismiss
                && let Some(review_id) = status.review_id.clone()
            {
                let this = this.clone();
                let who = status.name().to_owned();
                items.push(
                    MenuItem::new("hosted.reviewer-menu.dismiss", "Dismiss Review…")
                        .icon(LucideIcon::CircleSlash)
                        .on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.start_dismiss(&review_id, &who, window, cx);
                            });
                        }),
                );
            }
            if actions.remove {
                let this = this.clone();
                let reviewer = status.reviewer.clone();
                items.push(
                    MenuItem::new("hosted.reviewer-menu.remove", "Remove Reviewer")
                        .icon(LucideIcon::UserMinus)
                        .destructive()
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.remove_reviewer(&reviewer, cx));
                        }),
                );
            }
            let menu = match self
                .reviewer_menus
                .iter()
                .position(|(r, _)| r.same_as(&status.reviewer))
            {
                Some(at) => self.reviewer_menus.swap_remove(at).1,
                None => cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(240.))),
            };
            menu.update(cx, |menu, cx| menu.set_items(items, cx));
            menus.push((status.reviewer, menu));
        }
        self.reviewer_menus = menus;
    }

    /// Runs a change to the selected pull request's reviewers, then reads
    /// them again. `what` names it for the error.
    fn change_reviewers(
        &mut self,
        what: String,
        change: impl for<'a> FnOnce(
            &'a dyn bonsai_providers::Provider,
            &'a str,
            &'a str,
            u64,
        )
            -> bonsai_providers::BoxFuture<'a, bonsai_providers::Result<()>>
        + 'static,
        done: impl FnOnce(&mut Self, u64) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if item.pull.is_none() || self.changing_reviewers.is_some() {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        self.changing_reviewers = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = change(provider.as_ref(), &api, &target.full_name, number).await;
            let _ = this.update(cx, |this, cx| {
                this.changing_reviewers = None;
                match result {
                    Ok(()) => {
                        done(this, number);
                        this.changed_here(number, cx);
                    }
                    Err(error) => {
                        this.action_error =
                            Some((number, format!("Couldn't {what}: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Takes `reviewer`'s review request off the selected pull request.
    pub fn remove_reviewer(&mut self, reviewer: &Reviewer, cx: &mut Context<Self>) {
        let asked = reviewer.clone();
        let gone = reviewer.clone();
        self.change_reviewers(
            format!("remove {}", reviewer.name()),
            move |provider, api, full_name, number| {
                Box::pin(async move {
                    provider
                        .remove_reviewer(api, full_name, number, &asked)
                        .await
                })
            },
            move |this, number| {
                if let Some(pull) = this.item_mut(number).and_then(|item| item.pull.as_mut()) {
                    pull.reviewers.retain(|r| !r.same_as(&gone));
                }
                if let Some(ReviewerStates::Loaded(Some(states))) =
                    this.reviewer_states.get_mut(&number)
                {
                    states.retain(|s| !s.reviewer.same_as(&gone));
                }
            },
            cx,
        );
    }

    /// Asks `reviewer`, who has reviewed, to review the selected pull
    /// request again.
    pub fn rerequest_review(&mut self, reviewer: &Reviewer, cx: &mut Context<Self>) {
        let asked = reviewer.clone();
        let again = reviewer.clone();
        self.change_reviewers(
            format!("ask {} to review again", reviewer.name()),
            move |provider, api, full_name, number| {
                Box::pin(async move {
                    provider
                        .rerequest_review(api, full_name, number, &asked)
                        .await
                })
            },
            move |this, number| {
                if let Some(pull) = this.item_mut(number).and_then(|item| item.pull.as_mut())
                    && !pull.reviewers.iter().any(|r| r.same_as(&again))
                {
                    pull.reviewers.push(again);
                }
            },
            cx,
        );
    }

    /// Opens the box asking why `who`'s review is dismissed.
    pub fn start_dismiss(
        &mut self,
        review_id: &str,
        who: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(number) = self.selected else {
            return;
        };
        let message = cx.new(|cx| {
            InputState::new(window, cx).placeholder(format!("Why dismiss {who}'s review?"))
        });
        cx.observe(&message, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&message, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.send_dismiss(cx);
            }
        })
        .detach();
        message.update(cx, |input, cx| input.focus(window, cx));
        self.dismissing = Some(Dismissing {
            number,
            review_id: review_id.to_owned(),
            who: who.to_owned(),
            message,
            sending: false,
        });
        self.action_error = None;
        cx.notify();
    }

    /// The review being dismissed, while its box is open.
    #[must_use]
    pub fn dismissing(&self) -> Option<&Dismissing> {
        self.dismissing.as_ref()
    }

    pub fn cancel_dismiss(&mut self, cx: &mut Context<Self>) {
        if self.dismissing.as_ref().is_some_and(|d| !d.sending) {
            self.dismissing = None;
            cx.notify();
        }
    }

    /// Dismisses the review with the message typed; a message is needed.
    pub fn send_dismiss(&mut self, cx: &mut Context<Self>) {
        let Some(dismissing) = self.dismissing.as_mut() else {
            return;
        };
        let message = dismissing.message.read(cx).value().trim().to_owned();
        if message.is_empty() || dismissing.sending {
            return;
        }
        let number = dismissing.number;
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let Some(dismissing) = self.dismissing.as_mut() else {
            return;
        };
        dismissing.sending = true;
        let review_id = dismissing.review_id.clone();
        let who = dismissing.who.clone();
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .dismiss_review(&api, &target.full_name, number, &review_id, &message)
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.dismissing = None;
                        this.changed_here(number, cx);
                    }
                    Err(error) => {
                        if let Some(dismissing) = this.dismissing.as_mut() {
                            dismissing.sending = false;
                        }
                        this.action_error = Some((
                            number,
                            format!("Couldn't dismiss {who}'s review: {error}").into(),
                        ));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Who has been asked to review a pull request and where each review
    /// stands, each with its menu, and a menu to ask someone else.
    pub(super) fn render_reviewers(
        view: &Entity<Self>,
        this: &Self,
        item: &Item,
        cx: &App,
    ) -> Option<AnyElement> {
        item.pull.as_ref()?;
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let can_ask = item.state.is_open() && this.can_request_reviewers();
        let shown = shown_reviewers(item, this.reviewer_states.get(&item.number));
        if shown.is_empty() && !can_ask {
            return None;
        }
        // Some hosts leave reviewers out of their lists of pull requests.
        let unlisted = this
            .session()
            .ok()
            .filter(|(_, _, provider)| !provider.lists_reviewers())
            .map(|(_, _, provider)| provider.kind().name());
        let loading = matches!(
            this.reviewer_states.get(&item.number),
            Some(ReviewerStates::Loading)
        );
        let busy = this.requesting_review == Some(item.number)
            || this.changing_reviewers == Some(item.number);
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .child(div().text_color(c.muted_foreground).child("Reviewers"));
        if shown.is_empty() {
            let note = if loading {
                "Loading…".to_owned()
            } else {
                unlisted.map_or_else(
                    || "No one asked yet".to_owned(),
                    |host| format!("See them on {host}"),
                )
            };
            row = row.child(div().italic().text_color(c.muted_foreground).child(note));
        }
        for (i, status) in shown.iter().enumerate() {
            row = row.child(Self::reviewer_chip(this, i, status, &theme));
        }
        if busy {
            row = row.child(div().text_color(c.muted_foreground).child("Saving…"));
        } else if can_ask {
            let style = theme.clone();
            row = row.child(
                Menu::new(&this.reviewers_menu, "Request review")
                    .trigger_style_with(move |button| {
                        style_button(
                            button,
                            false,
                            ButtonVariant::Ghost,
                            ButtonSize::IconSm,
                            &style,
                        )
                    })
                    .trigger(
                        lucide(LucideIcon::UserPlus)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    ),
            );
        }
        let dismiss = this
            .dismissing
            .as_ref()
            .filter(|d| d.number == item.number)
            .map(|d| Self::render_dismiss(view, d, &theme, cx));
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(row)
                .children(this.reviewers_stale(item.number).map(|why| {
                    super::stale_note(
                        "hosted.reviewers.stale",
                        format!("Reviews not updated. {why}"),
                        cx,
                    )
                }))
                .children(dismiss)
                .into_any_element(),
        )
    }

    /// One reviewer, the state of their review shown by a dot and in
    /// words; a menu when anything can be done about it.
    fn reviewer_chip(
        this: &Self,
        i: usize,
        status: &ReviewerStatus,
        theme: &UiTheme,
    ) -> AnyElement {
        let label = format!("{} · {}", status.name(), status.state.describe());
        let mut tag =
            Tag::new(("hosted.reviewer", i), label.clone()).dot(state_color(status.state, theme));
        if status.reviewer.is_team() {
            tag = tag.icon(LucideIcon::Users);
        }
        let menu = this
            .reviewer_menus
            .iter()
            .find(|(r, _)| r.same_as(&status.reviewer))
            .map(|(_, menu)| menu.clone());
        let tip = SharedString::from(match &status.reviewer {
            Reviewer::Person(username) if status.display_name.is_some() => username.clone(),
            Reviewer::Team { slug, .. } => format!("Team {slug}"),
            Reviewer::Person(_) => label.clone(),
        });
        match menu {
            Some(menu) => {
                let style = theme.clone();
                Menu::new(&menu, format!("Actions for {}", status.name()))
                    .trigger_style_with(move |button| {
                        style_button(button, false, ButtonVariant::Ghost, ButtonSize::Sm, &style)
                            .px(px(0.))
                            .h_auto()
                    })
                    .trigger(
                        div().flex().items_center().gap(px(2.)).child(tag).child(
                            lucide(LucideIcon::ChevronDown)
                                .size(px(12.))
                                .text_color(theme.colors.muted_foreground),
                        ),
                    )
                    .into_any_element()
            }
            None => div()
                .id(("hosted.reviewer.tip", i))
                .child(tag)
                .tooltip(move |_, cx| crate::ui::tooltip::text_tooltip(tip.clone(), cx))
                .into_any_element(),
        }
    }

    /// The message box that dismisses a review, with Dismiss and Cancel.
    fn render_dismiss(
        view: &Entity<Self>,
        dismissing: &Dismissing,
        theme: &UiTheme,
        cx: &App,
    ) -> AnyElement {
        let c = &theme.colors;
        let empty = dismissing.message.read(cx).value().trim().is_empty();
        let sending = dismissing.sending;
        let send = view.clone();
        let cancel = view.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(c.border)
            .text_xs()
            .child(div().text_color(c.muted_foreground).child(format!(
                "Dismiss {}'s review. They're told why, and it no longer counts toward merging.",
                dismissing.who
            )))
            .child(
                Input::new(&dismissing.message)
                    .aria_label("Why the review is dismissed")
                    .disabled(sending),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        Button::new("hosted.dismiss.cancel")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .label("Cancel")
                            .disabled(sending)
                            .on_click(move |_, _, cx| {
                                cancel.update(cx, HostedView::cancel_dismiss);
                            }),
                    )
                    .child(
                        Button::new("hosted.dismiss.send")
                            .variant(ButtonVariant::Destructive)
                            .size(ButtonSize::Sm)
                            .label(if sending {
                                "Dismissing…"
                            } else {
                                "Dismiss Review"
                            })
                            .disabled(empty || sending)
                            .on_click(move |_, _, cx| {
                                send.update(cx, HostedView::send_dismiss);
                            }),
                    ),
            )
            .into_any_element()
    }
}

/// Whether `person` is already asked, by username.
#[must_use]
pub fn is_asked(asked: &[Reviewer], person: &Person) -> bool {
    asked.iter().any(|a| a.is_person(&person.username))
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{ReviewState, Reviewer, ReviewerStatus};

    use super::{ReviewerActions, reviewer_actions};

    fn status(state: ReviewState, review_id: Option<&str>) -> ReviewerStatus {
        ReviewerStatus {
            state,
            review_id: review_id.map(str::to_owned),
            ..ReviewerStatus::requested(Reviewer::Person("grace".into()))
        }
    }

    #[test]
    fn offers_what_the_review_and_the_host_allow() {
        let every = ReviewerActions {
            remove: true,
            rerequest: true,
            dismiss: true,
        };
        let all = |s: &ReviewerStatus| reviewer_actions(s, true, every);
        assert_eq!(
            all(&status(ReviewState::Requested, None)),
            ReviewerActions {
                remove: true,
                rerequest: false,
                dismiss: false
            }
        );
        assert_eq!(
            all(&status(ReviewState::Approved, Some("9"))),
            ReviewerActions {
                remove: false,
                rerequest: true,
                dismiss: true
            }
        );
        // A comment can't be dismissed, nor a review without an id.
        assert!(!all(&status(ReviewState::Commented, Some("9"))).dismiss);
        assert!(!all(&status(ReviewState::ChangesRequested, None)).dismiss);
        // Nothing on a closed pull request, nor what the host can't do.
        let approved = status(ReviewState::Approved, Some("9"));
        assert!(!reviewer_actions(&approved, false, every).any());
        assert!(!reviewer_actions(&approved, true, ReviewerActions::default()).any());
    }
}
