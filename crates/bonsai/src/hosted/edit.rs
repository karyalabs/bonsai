//! Editing an item's title, description and labels, and creating labels.

use bonsai_providers::{ItemEdit, Label};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::account_provider,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        input::{Input, InputEvent, InputState},
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
    },
};

use super::{Availability, HostedView, Item, display::label_color_for, label_color};

/// An item's title, description and labels while they are edited.
pub struct Editing {
    pub number: u64,
    pub title: Entity<InputState>,
    /// The description, in Markdown.
    pub body: Entity<TextareaState>,
    /// The chosen label names, in the order they were chosen.
    pub labels: Vec<String>,
    /// A label name to add to the repository.
    pub new_label: Entity<InputState>,
    _enter: gpui_kit::Subscription,
    _new_label_enter: gpui_kit::Subscription,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoLabels {
    Loading,
    Loaded(Vec<Label>),
    Failed(SharedString),
}

impl HostedView {
    /// Whether the host has an issue tracker, for New Issue.
    #[must_use]
    pub fn has_issues(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone()).has_issues()
            }
            _ => true,
        }
    }

    /// Whether this repository's provider has labels.
    #[must_use]
    pub fn supports_labels(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone())
                    .capabilities()
                    .labels
            }
            _ => false,
        }
    }

    /// The title and labels being edited, if any.
    #[must_use]
    pub fn editing(&self) -> Option<&Editing> {
        self.editing.as_ref()
    }

    /// The repository's labels, once an edit has asked for them.
    #[must_use]
    pub fn repo_labels(&self) -> Option<&RepoLabels> {
        self.repo_labels.as_ref()
    }

    /// Starts editing the selected item's title, description and labels.
    pub fn start_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let title = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Title");
            input.set_value(item.title.clone(), window, cx);
            input
        });
        cx.observe(&title, |_, _, cx| cx.notify()).detach();
        title.update(cx, |input, cx| input.focus(window, cx));
        let body = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .rows(8)
                .placeholder("Describe it (Markdown)");
            input.set_value(item.body.clone(), window, cx);
            input
        });
        cx.observe(&body, |_, _, cx| cx.notify()).detach();
        // Enter in the title saves.
        let enter = cx.subscribe(&title, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_edit(cx);
            }
        });
        let new_label = cx.new(|cx| InputState::new(window, cx).placeholder("New label"));
        cx.observe(&new_label, |_, _, cx| cx.notify()).detach();
        let new_label_enter = cx.subscribe_in(
            &new_label,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.create_label(window, cx);
                }
            },
        );
        self.editing = Some(Editing {
            number: item.number,
            title,
            body,
            labels: item.labels.iter().map(|l| l.name.clone()).collect(),
            new_label,
            _enter: enter,
            _new_label_enter: new_label_enter,
        });
        self.label_error = None;
        self.action_error = None;
        if self.supports_labels() && !matches!(self.repo_labels, Some(RepoLabels::Loaded(_))) {
            self.load_repo_labels(cx);
        }
        cx.notify();
    }

    fn load_repo_labels(&mut self, cx: &mut Context<Self>) {
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.repo_labels = Some(RepoLabels::Failed(error));
                return;
            }
        };
        self.repo_labels = Some(RepoLabels::Loading);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.repo_labels(&api, &target.full_name).await;
            let _ = this.update(cx, |this, cx| {
                this.repo_labels = Some(match result {
                    Ok(labels) => RepoLabels::Loaded(labels),
                    Err(error) => RepoLabels::Failed(error.to_string().into()),
                });
                cx.notify();
            });
        }));
    }

    /// Stops editing without saving.
    pub fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        cx.notify();
    }

    /// Adds a label to the edit, or takes it off.
    pub fn toggle_edit_label(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.as_mut() else {
            return;
        };
        if let Some(i) = editing.labels.iter().position(|l| l == name) {
            editing.labels.remove(i);
        } else {
            editing.labels.push(name.to_owned());
        }
        cx.notify();
    }

    /// Whether labels can be added to the repository from the editor.
    #[must_use]
    pub fn can_create_labels(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_create_labels())
    }

    /// Why the last label couldn't be added, if it couldn't.
    #[must_use]
    pub fn label_error(&self) -> Option<&SharedString> {
        self.label_error.as_ref()
    }

    /// Adds the label named in the editor to the repository and to the
    /// edit. A name the repository already has is just chosen.
    pub fn create_label(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating_label.is_some() {
            return;
        }
        let Some(editing) = self.editing.as_ref() else {
            return;
        };
        let name = editing.new_label.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let input = editing.new_label.clone();
        input.update(cx, |input, cx| input.set_value("", window, cx));
        self.label_error = None;
        let existing = self.selected().and_then(|item| {
            self.label_choices(item)
                .into_iter()
                .find(|label| label.name.eq_ignore_ascii_case(&name))
        });
        if let Some(label) = existing {
            if self
                .editing
                .as_ref()
                .is_some_and(|editing| !editing.labels.contains(&label.name))
            {
                self.toggle_edit_label(&label.name, cx);
            }
            cx.notify();
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.label_error = Some(error);
                cx.notify();
                return;
            }
        };
        let color = label_color_for(&name);
        self.creating_label = Some(name.clone());
        cx.notify();
        self.create_label_task = Some(cx.spawn(async move |this, cx| {
            let result = provider
                .create_label(&api, &target.full_name, &name, color)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.creating_label = None;
                this.create_label_task = None;
                match result {
                    Ok(label) => {
                        if let Some(RepoLabels::Loaded(labels)) = &mut this.repo_labels {
                            labels.push(label.clone());
                        } else {
                            this.repo_labels = Some(RepoLabels::Loaded(vec![label.clone()]));
                        }
                        if let Some(editing) = this.editing.as_mut()
                            && !editing.labels.contains(&label.name)
                        {
                            editing.labels.push(label.name);
                        }
                    }
                    Err(error) => {
                        this.label_error = Some(format!("Couldn't add {name}: {error}").into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The labels an edit can choose from: the repository's, then any the
    /// item has that the repository list doesn't.
    fn label_choices(&self, item: &Item) -> Vec<Label> {
        let mut choices = match &self.repo_labels {
            Some(RepoLabels::Loaded(labels)) => labels.clone(),
            _ => Vec::new(),
        };
        for label in &item.labels {
            if !choices.iter().any(|c| c.name == label.name) {
                choices.push(label.clone());
            }
        }
        choices
    }

    /// Saves the edited title, description and labels on the provider.
    pub fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.as_ref() else {
            return;
        };
        let number = editing.number;
        let Some(item) = self.items.iter().find(|i| i.number == number).cloned() else {
            return;
        };
        if self.saving_edit.is_some() {
            return;
        }
        let title = editing.title.read(cx).value().trim().to_owned();
        if title.is_empty() {
            self.action_error = Some((number, "The title can't be empty.".into()));
            cx.notify();
            return;
        }
        let names: Vec<String> = editing.labels.clone();
        let old: Vec<&str> = item.labels.iter().map(|l| l.name.as_str()).collect();
        let body = editing.body.read(cx).value().trim_end().to_owned();
        let edit = ItemEdit {
            title: (title != item.title).then(|| title.clone()),
            body: (body != item.body.trim_end()).then_some(body),
            labels: (names.iter().map(String::as_str).collect::<Vec<_>>() != old)
                .then(|| names.clone()),
            base: None,
        };
        if edit == ItemEdit::default() {
            self.editing = None;
            cx.notify();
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
        let labels: Vec<Label> = {
            let choices = self.label_choices(&item);
            names
                .iter()
                .map(|name| {
                    choices
                        .iter()
                        .find(|c| &c.name == name)
                        .cloned()
                        .unwrap_or_else(|| Label {
                            name: name.clone(),
                            color: None,
                        })
                })
                .collect()
        };
        let kind = self.item_kind();
        self.saving_edit = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .edit_item(&api, &target.full_name, kind, number, &edit)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saving_edit = None;
                match result {
                    Ok(()) => {
                        this.reread_events(number, cx);
                        if let Some(item) = this.item_mut(number) {
                            if let Some(title) = edit.title {
                                item.title = title;
                            }
                            if let Some(body) = edit.body {
                                item.body = body;
                            }
                            if edit.labels.is_some() {
                                item.labels = labels;
                            }
                        }
                        if this.editing.as_ref().is_some_and(|e| e.number == number) {
                            this.editing = None;
                        }
                        // A title can make a Gitea pull request a draft,
                        // and GitLab's rules can read it.
                        this.refresh_readiness(number, cx);
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The title input, label chips and Save and Cancel, in place of the
    /// title while an item is edited.
    pub(super) fn render_editor(
        view: &Entity<Self>,
        this: &Self,
        editing: &Editing,
        item: &Item,
        cx: &App,
    ) -> AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let saving = this.saving_edit == Some(item.number);
        let mut column = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                Input::new(&editing.title)
                    .aria_label("Title")
                    .disabled(saving),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(c.muted_foreground)
                            .child("Description"),
                    )
                    .child(Textarea::new(&editing.body).aria_label("Description")),
            );
        if this.supports_labels() {
            let mut chips = div().flex().flex_wrap().gap(px(6.));
            for (i, label) in this.label_choices(item).into_iter().enumerate() {
                let chosen = editing.labels.contains(&label.name);
                let dot = label_color(&label).unwrap_or(c.muted_foreground);
                let toggle = view.clone();
                let name = label.name.clone();
                chips = chips.child(
                    div()
                        .id(("hosted.edit-label", i))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(999.))
                        .border_1()
                        .text_xs()
                        .cursor_pointer()
                        .when(chosen, |this| {
                            this.border_color(c.primary)
                                .bg(c.primary.opacity(0.12))
                                .text_color(c.foreground)
                        })
                        .when(!chosen, |this| {
                            this.border_color(c.border)
                                .text_color(c.muted_foreground)
                                .hover(|this| this.bg(c.muted))
                        })
                        .child(
                            lucide(if chosen {
                                LucideIcon::Check
                            } else {
                                LucideIcon::Plus
                            })
                            .size(px(11.))
                            .text_color(if chosen {
                                c.primary
                            } else {
                                c.muted_foreground
                            }),
                        )
                        .child(div().size(px(8.)).rounded(px(999.)).bg(dot))
                        .child(label.name)
                        .when(!saving, |this| {
                            this.on_click(move |_, _, cx| {
                                toggle.update(cx, |this, cx| this.toggle_edit_label(&name, cx));
                            })
                        }),
                );
            }
            let status = match &this.repo_labels {
                Some(RepoLabels::Loading) => {
                    Some(("Loading labels…".to_owned(), c.muted_foreground))
                }
                Some(RepoLabels::Failed(error)) => {
                    Some((format!("Couldn't load labels: {error}"), c.destructive))
                }
                Some(RepoLabels::Loaded(labels)) if labels.is_empty() && item.labels.is_empty() => {
                    Some((
                        "This repository has no labels.".to_owned(),
                        c.muted_foreground,
                    ))
                }
                _ => None,
            };
            let status = this
                .label_error
                .as_ref()
                .map(|error| (error.to_string(), c.destructive))
                .or(status);
            let creator = this.can_create_labels().then(|| {
                let creating = this.creating_label.is_some();
                let empty = editing.new_label.read(cx).value().trim().is_empty();
                let create = view.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div().w(px(200.)).child(
                            Input::new(&editing.new_label)
                                .aria_label("New label")
                                .disabled(saving || creating),
                        ),
                    )
                    .child(
                        Button::new("hosted.create-label")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Plus)
                                    .size(px(14.))
                                    .text_color(c.foreground),
                            )
                            .label(if creating { "Adding…" } else { "Add Label" })
                            .disabled(saving || creating || empty)
                            .on_click(move |_, window, cx| {
                                create.update(cx, |this, cx| this.create_label(window, cx));
                            }),
                    )
            });
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(c.muted_foreground)
                            .child("Labels"),
                    )
                    .child(chips)
                    .children(creator)
                    .when_some(status, |this, (text, color)| {
                        this.child(div().text_xs().text_color(color).child(text))
                    }),
            );
        }
        let save = view.clone();
        let cancel = view.clone();
        let empty = editing.title.read(cx).value().trim().is_empty();
        column
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        Button::new("hosted.edit-save")
                            .variant(ButtonVariant::Default)
                            .size(ButtonSize::Sm)
                            .label(if saving { "Saving…" } else { "Save" })
                            .disabled(saving || empty)
                            .on_click(move |_, _, cx| save.update(cx, Self::save_edit)),
                    )
                    .child(
                        Button::new("hosted.edit-cancel")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .label("Cancel")
                            .disabled(saving)
                            .on_click(move |_, _, cx| cancel.update(cx, Self::cancel_edit)),
                    ),
            )
            .into_any_element()
    }
}
