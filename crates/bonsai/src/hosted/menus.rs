//! The menus that ask for reviewers, set assignees and set a milestone,
//! with the people and milestones they offer, and drawing an item's
//! assignees and milestone.

use bonsai_providers::{Milestone, Person, ProviderKind, Reviewer};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, IntoElement, ParentElement as _, SharedString, Styled, div, px,
};

use crate::ui::{
    button::{ButtonSize, ButtonVariant, style_button},
    menu::{Menu, MenuItem},
    tag::Tag,
    theme::UiTheme,
};

use super::{Files, HostedKind, HostedView, Item, due_text, reviewers};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Candidates {
    Loading,
    Loaded(Vec<Person>),
    Failed(SharedString),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Milestones {
    Loading,
    Loaded(Vec<Milestone>),
    Failed(SharedString),
}

impl HostedView {
    /// Whether this account can ask for reviewers from here.
    #[must_use]
    pub fn can_request_reviewers(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_request_reviewers())
    }

    /// The menu that asks for a review.
    #[cfg(test)]
    pub(crate) fn reviewers_menu(&self) -> &gpui_kit::Entity<crate::ui::menu::MenuState> {
        &self.reviewers_menu
    }

    /// Who can be asked to review, once read.
    #[must_use]
    pub fn candidates(&self) -> Option<&Candidates> {
        self.candidates.as_ref()
    }

    /// The reviewer menu opened: reads who it can offer, the first time
    /// (the people and teams, kept for the repository), and the pull
    /// request's changed files where `CODEOWNERS` says who should review.
    pub fn load_reviewer_choices(&mut self, cx: &mut Context<Self>) {
        self.load_candidates(cx);
        self.load_teams(cx);
        if self.selected.is_some() && self.owners_wanted != self.selected {
            self.owners_wanted = self.selected;
            self.load_files(cx);
        }
    }

    /// The assignees menu opened, or `@` was typed in a comment: reads
    /// who can be assigned, the first time.
    pub fn load_assignee_choices(&mut self, cx: &mut Context<Self>) {
        self.load_candidates(cx);
    }

    /// The milestone menu opened: reads the milestones, the first time.
    pub fn load_milestone_choices(&mut self, cx: &mut Context<Self>) {
        self.load_milestones(cx);
    }

    /// Reads who can be assigned with the item where that is what names
    /// its assignees: a host other than GitHub, which gives usernames
    /// alone, and an assignee nothing read so far has a name for.
    pub(super) fn load_assignee_names(&mut self, cx: &mut Context<Self>) {
        if self.candidates.is_some() {
            return;
        }
        let Some(item) = self.selected() else {
            return;
        };
        if item
            .assignees
            .iter()
            .all(|name| self.display_name(name).is_some())
            || self.provider_kind() == Some(ProviderKind::GitHub)
        {
            return;
        }
        self.load_candidates(cx);
    }

    /// Reads who can be asked to review or be assigned, once for the
    /// repository; a read that failed is tried again.
    fn load_candidates(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.candidates,
            Some(Candidates::Loading | Candidates::Loaded(_))
        ) || self.selected().is_none()
        {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        let wanted = match self.kind {
            HostedKind::PullRequests => provider.can_request_reviewers() || provider.can_assign(),
            HostedKind::Issues => provider.can_assign(),
        };
        if !wanted {
            return;
        }
        self.candidates = Some(Candidates::Loading);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.reviewer_candidates(&api, &target.full_name).await;
            let _ = this.update(cx, |this, cx| {
                // Read for a remote or account no longer shown.
                if this.target() != Some(&target) {
                    return;
                }
                this.candidates = Some(match result {
                    Ok(people) => Candidates::Loaded(people),
                    Err(error) => Candidates::Failed(error.to_string().into()),
                });
                this.reviewers_menu_for = None;
                this.assignees_menu_for = None;
                // An `@` typed while they were read offers them now.
                this.refresh_mentions(cx);
                cx.notify();
            });
        }));
        // The menus say they're loading.
        self.reviewers_menu_for = None;
        self.assignees_menu_for = None;
        cx.notify();
    }

    /// The people `CODEOWNERS` names for `item`'s changed files, by
    /// username, once its files are loaded: not teams or email addresses,
    /// and not its author.
    #[must_use]
    pub fn owners_of(&self, item: &Item) -> Vec<String> {
        let (Some(rules), Some(Files::Loaded(files))) =
            (self.code_owners.as_ref(), self.files.get(&item.number))
        else {
            return Vec::new();
        };
        rules.people(files.iter().map(|f| f.path.as_str()), &item.author.username)
    }

    /// The people who can still be asked to review `item`: not its author
    /// and not anyone already asked or who has reviewed it. Code owners of its changed files come
    /// first.
    #[must_use]
    pub fn reviewer_choices(&self, item: &Item) -> Vec<Person> {
        let Some(Candidates::Loaded(people)) = &self.candidates else {
            return Vec::new();
        };
        let asked = self.asked_reviewers(item);
        let mut choices = people
            .iter()
            .filter(|person| !person.username.eq_ignore_ascii_case(&item.author.username))
            .filter(|person| !reviewers::is_asked(&asked, person))
            .cloned()
            .collect::<Vec<_>>();
        let owners = self.owners_of(item);
        choices.sort_by_key(|person| {
            !owners
                .iter()
                .any(|owner| owner.eq_ignore_ascii_case(&person.username))
        });
        choices
    }

    /// Builds the reviewer menu for the selected pull request when it, or
    /// who it can offer, has changed.
    pub(super) fn update_reviewers_menu(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().filter(|item| item.pull.is_some()).cloned() else {
            return;
        };
        let asked = self.asked_reviewers(&item);
        let owners = self.owners_of(&item);
        let key = (item.number, asked, owners.clone());
        if self.reviewers_menu_for.as_ref() == Some(&key) {
            return;
        }
        self.reviewers_menu_for = Some(key);
        let this = cx.entity().downgrade();
        let choices = self.reviewer_choices(&item);
        let heading = MenuItem::label("hosted.reviewers.heading", "Request Review");
        let teams = self.team_items(&item, &this);
        let mut items: Vec<MenuItem> = if choices.is_empty() {
            let note = match &self.candidates {
                None | Some(Candidates::Loading) => "Loading…",
                Some(Candidates::Failed(_)) => "Couldn't load who can review.",
                Some(Candidates::Loaded(_)) => "No one else can review this.",
            };
            vec![heading, MenuItem::label("hosted.reviewers.none", note)]
        } else {
            std::iter::once(heading)
                .chain(choices.into_iter().enumerate().map(|(index, person)| {
                    let this = this.clone();
                    let username = person.username.clone();
                    let mut entry =
                        MenuItem::new(("hosted.reviewer.choice", index), person.name().to_owned());
                    let owner = owners
                        .iter()
                        .any(|owner| owner.eq_ignore_ascii_case(&person.username));
                    match (owner, person.display_name.is_some()) {
                        (true, true) => {
                            entry = entry.description(format!("{} · Code owner", person.username));
                        }
                        (true, false) => entry = entry.description("Code owner"),
                        (false, true) => entry = entry.description(person.username.clone()),
                        (false, false) => {}
                    }
                    entry.on_click(move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.request_review(&Reviewer::Person(username.clone()), cx);
                        });
                    })
                }))
                .collect()
        };
        items.extend(teams);
        self.reviewers_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Whether this account can assign pull requests and issues from here.
    #[must_use]
    pub fn can_assign(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_assign())
    }

    /// The people `item` can be assigned to, with the ones it is assigned
    /// to first, including any the candidate list leaves out.
    #[must_use]
    pub fn assignee_choices(&self, item: &Item) -> Vec<(String, Option<String>, bool)> {
        let mut choices: Vec<(String, Option<String>, bool)> = item
            .assignees
            .iter()
            .map(|name| (name.clone(), None, true))
            .collect();
        if let Some(Candidates::Loaded(people)) = &self.candidates {
            for person in people {
                if let Some(choice) = choices
                    .iter_mut()
                    .find(|(name, ..)| name.eq_ignore_ascii_case(&person.username))
                {
                    choice.1.clone_from(&person.display_name);
                } else {
                    choices.push((person.username.clone(), person.display_name.clone(), false));
                }
            }
        }
        choices
    }

    pub(super) fn update_assignees_menu(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let key = (item.number, item.assignees.clone());
        if self.assignees_menu_for.as_ref() == Some(&key) {
            return;
        }
        self.assignees_menu_for = Some(key);
        let this = cx.entity().downgrade();
        let heading = MenuItem::label("hosted.assignees.heading", "Assignees");
        let choices = self.assignee_choices(&item);
        let mut items = vec![heading];
        if choices.is_empty() {
            let note = match &self.candidates {
                None | Some(Candidates::Loading) => "Loading…",
                Some(Candidates::Failed(_)) => "Couldn't load who can be assigned.",
                Some(Candidates::Loaded(_)) => "No one can be assigned.",
            };
            items.push(MenuItem::label("hosted.assignees.none", note));
        }
        for (index, (username, display, assigned)) in choices.into_iter().enumerate() {
            let this = this.clone();
            let mut entry = MenuItem::new(
                ("hosted.assignee.choice", index),
                display.clone().unwrap_or_else(|| username.clone()),
            )
            .checked(assigned);
            if display.is_some() {
                entry = entry.description(username.clone());
            }
            items.push(entry.on_click(move |_, _, cx| {
                let _ = this.update(cx, |this, cx| this.toggle_assignee(&username, cx));
            }));
        }
        self.assignees_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Assigns the selected item to `username`, or takes it off them.
    pub fn toggle_assignee(&mut self, username: &str, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if self.assigning.is_some() {
            return;
        }
        let mut assignees = item.assignees.clone();
        if let Some(i) = assignees
            .iter()
            .position(|name| name.eq_ignore_ascii_case(username))
        {
            assignees.remove(i);
        } else {
            assignees.push(username.to_owned());
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let kind = self.item_kind();
        self.assigning = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_assignees(&api, &target.full_name, kind, number, &assignees)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.assigning = None;
                match result {
                    Ok(()) => {
                        if let Some(item) = this.item_mut(number) {
                            item.assignees = assignees;
                        }
                        this.reread_events(number, cx);
                    }
                    Err(error) => {
                        this.action_error =
                            Some((number, format!("Couldn't change assignees: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Whether this account can put pull requests and issues in
    /// milestones from here.
    #[must_use]
    pub fn can_set_milestone(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_set_milestone())
    }

    #[must_use]
    pub fn milestones(&self) -> Option<&Milestones> {
        self.milestones.as_ref()
    }

    /// Reads the repository's open milestones, once; a read that failed
    /// is tried again.
    fn load_milestones(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.milestones,
            Some(Milestones::Loading | Milestones::Loaded(_))
        ) || self.selected().is_none()
        {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        if !provider.can_set_milestone() {
            return;
        }
        self.milestones = Some(Milestones::Loading);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.milestones(&api, &target.full_name).await;
            let _ = this.update(cx, |this, cx| {
                if this.target() != Some(&target) {
                    return;
                }
                this.milestones = Some(match result {
                    Ok(milestones) => Milestones::Loaded(milestones),
                    Err(error) => Milestones::Failed(error.to_string().into()),
                });
                this.milestone_menu_for = None;
                cx.notify();
            });
        }));
        // The menu says it's loading.
        self.milestone_menu_for = None;
        cx.notify();
    }

    /// The milestones `item` can be put in: its own first when the open
    /// list leaves it out, such as a closed one.
    #[must_use]
    pub fn milestone_choices(&self, item: &Item) -> Vec<Milestone> {
        let mut choices = match &self.milestones {
            Some(Milestones::Loaded(milestones)) => milestones.clone(),
            _ => Vec::new(),
        };
        if let Some(current) = &item.milestone
            && !choices.iter().any(|m| m.id == current.id)
        {
            choices.insert(0, current.clone());
        }
        choices
    }

    pub(super) fn update_milestone_menu(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let current = item.milestone.as_ref().map(|m| m.id);
        let key = (item.number, current);
        if self.milestone_menu_for.as_ref() == Some(&key) {
            return;
        }
        self.milestone_menu_for = Some(key);
        let this = cx.entity().downgrade();
        let mut items = vec![MenuItem::label("hosted.milestone.heading", "Milestone")];
        let choices = self.milestone_choices(&item);
        if choices.is_empty() {
            let note = match &self.milestones {
                None | Some(Milestones::Loading) => "Loading…",
                Some(Milestones::Failed(_)) => "Couldn't load milestones.",
                Some(Milestones::Loaded(_)) => "This repository has no open milestones.",
            };
            items.push(MenuItem::label("hosted.milestone.none", note));
        }
        for (index, milestone) in choices.into_iter().enumerate() {
            let this = this.clone();
            let mut entry =
                MenuItem::new(("hosted.milestone.choice", index), milestone.title.clone())
                    .checked(current == Some(milestone.id));
            if let Some(due) = &milestone.due_on {
                entry = entry.description(due_text(due));
            }
            items.push(entry.on_click(move |_, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.set_milestone(Some(milestone.clone()), cx);
                });
            }));
        }
        if current.is_some() {
            items.push(MenuItem::separator());
            items.push(
                MenuItem::new("hosted.milestone.clear", "Remove from Milestone").on_click(
                    move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.set_milestone(None, cx));
                    },
                ),
            );
        }
        self.milestone_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Puts the selected item in `milestone`, or takes it out of its
    /// milestone with `None`. Choosing the milestone it is in takes it out.
    pub fn set_milestone(&mut self, milestone: Option<Milestone>, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if self.setting_milestone.is_some() {
            return;
        }
        let current = item.milestone.as_ref().map(|m| m.id);
        let milestone = milestone.filter(|m| Some(m.id) != current);
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let kind = self.item_kind();
        let id = milestone.as_ref().map(|m| m.id);
        self.setting_milestone = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_milestone(&api, &target.full_name, kind, number, id)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.setting_milestone = None;
                match result {
                    Ok(()) => {
                        if let Some(item) = this.item_mut(number) {
                            item.milestone = milestone;
                        }
                        this.reread_events(number, cx);
                    }
                    Err(error) => {
                        this.action_error = Some((
                            number,
                            format!("Couldn't change the milestone: {error}").into(),
                        ));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Asks `reviewer`, a person or a team, to review the selected pull
    /// request.
    pub fn request_review(&mut self, reviewer: &Reviewer, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if item.pull.is_none() || self.requesting_review.is_some() {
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
        self.requesting_review = Some(number);
        self.action_error = None;
        cx.notify();
        let reviewer = reviewer.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .request_reviewers(
                    &api,
                    &target.full_name,
                    number,
                    std::slice::from_ref(&reviewer),
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                this.requesting_review = None;
                match result {
                    Ok(()) => {
                        if let Some(pull) =
                            this.item_mut(number).and_then(|item| item.pull.as_mut())
                        {
                            pull.reviewers.push(reviewer.clone());
                        }
                        this.changed_here(number, cx);
                    }
                    Err(error) => {
                        this.action_error = Some((
                            number,
                            format!("Couldn't ask {} to review: {error}", reviewer.name()).into(),
                        ));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Who an item is assigned to, and a menu to change it.
    pub(super) fn render_assignees(this: &Self, item: &Item, cx: &App) -> Option<AnyElement> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let can_assign = this.can_assign();
        if item.assignees.is_empty() && !can_assign {
            return None;
        }
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .child(div().text_color(c.muted_foreground).child("Assignees"));
        if item.assignees.is_empty() {
            row = row.child(
                div()
                    .italic()
                    .text_color(c.muted_foreground)
                    .child("No one"),
            );
        }
        for (i, name) in item.assignees.iter().enumerate() {
            row = row.child(this.person_tag(("hosted.assignee", i), name));
        }
        if this.assigning == Some(item.number) {
            row = row.child(div().text_color(c.muted_foreground).child("Saving…"));
        } else if can_assign {
            let style = theme.clone();
            row = row.child(
                Menu::new(&this.assignees_menu, "Change assignees")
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
                        lucide(LucideIcon::UserCog)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    ),
            );
        }
        Some(row.into_any_element())
    }

    /// The milestone an item is in, and a menu to change it.
    pub(super) fn render_milestone(this: &Self, item: &Item, cx: &App) -> Option<AnyElement> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let can_set = this.can_set_milestone();
        if item.milestone.is_none() && !can_set {
            return None;
        }
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .child(div().text_color(c.muted_foreground).child("Milestone"));
        match &item.milestone {
            Some(milestone) => {
                row = row.child(
                    Tag::new("hosted.milestone", milestone.title.clone())
                        .icon(LucideIcon::Milestone),
                );
                if let Some(due) = &milestone.due_on {
                    row = row.child(div().text_color(c.muted_foreground).child(due_text(due)));
                }
            }
            None => {
                row = row.child(div().italic().text_color(c.muted_foreground).child("None"));
            }
        }
        if this.setting_milestone == Some(item.number) {
            row = row.child(div().text_color(c.muted_foreground).child("Saving…"));
        } else if can_set {
            let style = theme.clone();
            row = row.child(
                Menu::new(&this.milestone_menu, "Change milestone")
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
                        lucide(LucideIcon::Milestone)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    ),
            );
        }
        Some(row.into_any_element())
    }
}
