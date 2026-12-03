//! The Git Flow dialog: sets Git Flow up, starts feature, release and
//! hotfix branches, and finishes the open ones (CONTEXT.md: Git Flow).

use bonsai_git::{FlowBranch, FlowConfig, FlowKind, is_valid_ref_name};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

/// Starts the name of every operation the dialog runs, so it can tell
/// when one finishes.
pub const GIT_FLOW: &str = "Git Flow: ";

pub enum GitFlowEvent {
    Done,
}

/// What the dialog shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitFlowStatus {
    Loading,
    /// Not set up yet; the fields hold the settings to save.
    SetUp,
    Ready(FlowConfig),
}

pub struct GitFlowDialog {
    model: Entity<RepositoryModel>,
    status: GitFlowStatus,
    kind: FlowKind,
    name: Entity<InputState>,
    main: Entity<InputState>,
    develop: Entity<InputState>,
    tag_prefix: Entity<InputState>,
    running: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<GitFlowEvent> for GitFlowDialog {}

impl GitFlowDialog {
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let name = input("login-form", window, cx);
        let main = input("main", window, cx);
        let develop = input("develop", window, cx);
        let tag_prefix = input("none", window, cx);
        let mut subscriptions =
            vec![
                cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
                    if let RepositoryEvent::OperationFinished { name, error, .. } = event
                        && name.starts_with(GIT_FLOW)
                    {
                        this.running = false;
                        match error {
                            Some(error) => {
                                this.error = Some(error.clone());
                                cx.notify();
                            }
                            None => cx.emit(GitFlowEvent::Done),
                        }
                    }
                }),
            ];
        for field in [&name, &main, &develop, &tag_prefix] {
            subscriptions.push(cx.subscribe(
                field,
                |this, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        this.error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.confirm(cx),
                    _ => {}
                },
            ));
        }
        let mut this = Self {
            model,
            status: GitFlowStatus::Loading,
            kind: FlowKind::Feature,
            name,
            main,
            develop,
            tag_prefix,
            running: false,
            error: None,
            _subscriptions: subscriptions,
        };
        this.load(window, cx);
        this
    }

    #[must_use]
    pub fn status(&self) -> &GitFlowStatus {
        &self.status
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task =
            cx.background_spawn(
                async move { (repository.flow_config(), repository.flow_defaults()) },
            );
        cx.spawn_in(window, async move |this, cx| {
            let (config, defaults) = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match config {
                    Ok(Some(config)) => this.status = GitFlowStatus::Ready(config),
                    Ok(None) => {
                        this.main
                            .update(cx, |input, cx| input.set_value(defaults.main, window, cx));
                        this.develop.update(cx, |input, cx| {
                            input.set_value(defaults.develop, window, cx);
                        });
                        this.status = GitFlowStatus::SetUp;
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                if matches!(this.status, GitFlowStatus::Ready(_)) {
                    this.name.update(cx, |input, cx| input.focus(window, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_kind(&mut self, kind: FlowKind, cx: &mut Context<Self>) {
        self.kind = kind;
        self.error = None;
        cx.notify();
    }

    fn value(input: &Entity<InputState>, cx: &gpui_kit::App) -> String {
        input.read(cx).value().trim().to_owned()
    }

    /// The settings the set-up fields describe.
    fn typed_config(&self, cx: &gpui_kit::App) -> FlowConfig {
        let mut config = FlowConfig::with_main(&Self::value(&self.main, cx));
        config.develop = Self::value(&self.develop, cx);
        config.tag_prefix = Self::value(&self.tag_prefix, cx);
        config
    }

    /// The branch Start would create, when its name is usable.
    fn new_branch(&self, config: &FlowConfig, cx: &gpui_kit::App) -> Option<String> {
        let name = Self::value(&self.name, cx);
        let full = format!("{}{name}", config.prefix(self.kind));
        (!name.is_empty() && is_valid_ref_name(&full)).then_some(full)
    }

    /// The open feature, release and hotfix branches, by kind.
    #[must_use]
    pub fn open_branches(&self, cx: &gpui_kit::App) -> Vec<FlowBranch> {
        let GitFlowStatus::Ready(config) = &self.status else {
            return Vec::new();
        };
        self.model
            .read(cx)
            .snapshot()
            .map(|snapshot| {
                let mut open: Vec<FlowBranch> = snapshot
                    .branches
                    .iter()
                    .filter_map(|branch| config.branch(&branch.name))
                    .collect();
                open.sort_by_key(|b| {
                    (
                        FlowKind::ALL.iter().position(|k| *k == b.kind),
                        b.name.clone(),
                    )
                });
                open
            })
            .unwrap_or_default()
    }

    fn run(
        &mut self,
        what: String,
        operation: impl FnOnce(&bonsai_git::Repository) -> bonsai_git::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.running = true;
        self.error = None;
        self.model.update(cx, |model, cx| {
            model.run(format!("{GIT_FLOW}{what}"), operation, cx);
        });
        cx.notify();
    }

    /// Sets Git Flow up, or starts a branch: whatever the dialog shows.
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        match self.status.clone() {
            GitFlowStatus::Loading => {}
            GitFlowStatus::SetUp => {
                let config = self.typed_config(cx);
                if config.main.is_empty() || config.develop.is_empty() {
                    return;
                }
                self.run(
                    "set up".to_owned(),
                    move |repository| repository.set_up_flow(&config),
                    cx,
                );
            }
            GitFlowStatus::Ready(config) => {
                let Some(full) = self.new_branch(&config, cx) else {
                    return;
                };
                let (kind, name) = (self.kind, Self::value(&self.name, cx));
                self.run(
                    format!("start {full}"),
                    move |repository| repository.flow_start(&config, kind, &name),
                    cx,
                );
            }
        }
    }

    /// Finishes `branch` into its targets.
    pub fn finish(&mut self, branch: FlowBranch, cx: &mut Context<Self>) {
        let GitFlowStatus::Ready(config) = self.status.clone() else {
            return;
        };
        if self.running {
            return;
        }
        self.run(
            format!("finish {}", branch.full_name(&config)),
            move |repository| repository.flow_finish(&config, &branch).map(|_| ()),
            cx,
        );
    }
}

/// What finishing `branch` does, in a sentence.
fn finish_note(config: &FlowConfig, branch: &FlowBranch) -> String {
    let targets = config.targets(branch.kind).join(" and ");
    match branch.tag(config) {
        Some(tag) => format!("Merges into {targets}, tags {tag}, then deletes the branch."),
        None => format!("Merges into {targets}, then deletes the branch."),
    }
}

impl Render for GitFlowDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let label = |text: &'static str| div().text_xs().text_color(c.muted_foreground).child(text);
        let field = |text: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .flex_1()
                .child(label(text))
                .child(Input::new(input).aria_label(text))
        };
        let (description, body, action): (&str, gpui_kit::AnyElement, Option<&str>) = match &self
            .status
        {
            GitFlowStatus::Loading => (
                "Reading the repository's settings…",
                div().into_any_element(),
                None,
            ),
            GitFlowStatus::SetUp => (
                "Features branch off a development branch and come back to it; releases and hotfixes merge into production and are tagged there. Bonsai uses the same settings as the git-flow tool, and makes the development branch if there isn't one.",
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(field("Production branch", &self.main))
                            .child(field("Development branch", &self.develop)),
                    )
                    .child(field("Version tag prefix", &self.tag_prefix))
                    .child(label("Branches start with feature/, release/ and hotfix/."))
                    .into_any_element(),
                Some("Set Up Git Flow"),
            ),
            GitFlowStatus::Ready(config) => {
                let kind = self.kind;
                let mut kinds = ToggleGroup::new("git-flow.kind")
                    .aria_label("Branch kind")
                    .segmented(true)
                    .value([kind.label().to_owned()]);
                for option in FlowKind::ALL {
                    kinds = kinds.item(
                        ToggleGroupItem::new(
                            SharedString::from(format!("git-flow.kind.{}", option.label())),
                            option.label().to_owned(),
                        )
                        .aria_label(option.label())
                        .child(option.label()),
                    );
                }
                let this = cx.entity().downgrade();
                let kinds = kinds.on_change(move |next, _, cx| {
                    let Some(kind) = next
                        .first()
                        .and_then(|v| FlowKind::ALL.into_iter().find(|k| k.label() == v.as_ref()))
                    else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| this.set_kind(kind, cx));
                });
                let version = Self::value(&self.name, cx);
                let start_note = format!(
                    "Starts {} from {}{}.",
                    self.new_branch(config, cx).unwrap_or_else(|| format!(
                        "{}{}",
                        config.prefix(kind),
                        if kind.is_versioned() { "1.2.0" } else { "name" }
                    )),
                    config.base(kind),
                    if kind.is_versioned() && !version.is_empty() {
                        format!(", tagged {}{version} when it finishes", config.tag_prefix)
                    } else {
                        String::new()
                    }
                );
                let open = self.open_branches(cx);
                let running = self.running;
                let rows = open.into_iter().enumerate().map(|(i, branch)| {
                    let full = branch.full_name(config);
                    let note = finish_note(config, &branch);
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .py(px(4.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().text_sm().truncate().child(full.clone()))
                                .child(div().text_xs().text_color(c.muted_foreground).child(note)),
                        )
                        .child(
                            Button::new(SharedString::from(format!("git-flow.finish.{i}")))
                                .label("Finish")
                                .size(ButtonSize::Sm)
                                .variant(ButtonVariant::Outline)
                                .aria_label(format!("Finish {full}"))
                                .disabled(running)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.finish(branch.clone(), cx);
                                })),
                        )
                });
                let rows: Vec<_> = rows.collect();
                (
                    "Start a branch from where Git Flow keeps it, or finish one to merge it back.",
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(kinds)
                        .child(field(
                            if kind.is_versioned() {
                                "Version"
                            } else {
                                "Name"
                            },
                            &self.name,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(start_note),
                        )
                        .when(!rows.is_empty(), |this| {
                            this.child(
                                div()
                                    .mt(px(6.))
                                    .pt(px(10.))
                                    .border_t_1()
                                    .border_color(c.border)
                                    .flex()
                                    .flex_col()
                                    .child(label("OPEN BRANCHES"))
                                    .children(rows),
                            )
                        })
                        .into_any_element(),
                    Some("Start"),
                )
            }
        };
        let can_confirm = !self.running
            && match &self.status {
                GitFlowStatus::Loading => false,
                GitFlowStatus::SetUp => {
                    let config = self.typed_config(cx);
                    !config.main.is_empty()
                        && is_valid_ref_name(&config.develop)
                        && config.main != config.develop
                }
                GitFlowStatus::Ready(config) => self.new_branch(config, cx).is_some(),
            };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("git-flow.title", cx).child("Git Flow"))
            .child(dialog_description("git-flow.description", cx).child(description))
            .child(body)
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_sm().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("git-flow.close")
                            .variant(ButtonVariant::Outline)
                            .label("Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(GitFlowEvent::Done))),
                    )
                    .when_some(action, |this, action| {
                        this.child(
                            Button::new("git-flow.confirm")
                                .label(action)
                                .disabled(!can_confirm)
                                .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_finishing_does() {
        let mut config = FlowConfig::with_main("main");
        config.tag_prefix = "v".to_owned();
        assert_eq!(
            finish_note(&config, &config.branch("feature/login").unwrap()),
            "Merges into develop, then deletes the branch."
        );
        assert_eq!(
            finish_note(&config, &config.branch("release/2.0").unwrap()),
            "Merges into main and develop, tags v2.0, then deletes the branch."
        );
    }
}
