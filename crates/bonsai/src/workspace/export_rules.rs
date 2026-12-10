//! Export Rules: what an exported archive leaves out, and which files get
//! version details filled in, kept as `.gitattributes` lines that `git
//! archive` and hosts' source downloads follow.

use bonsai_git::{ExportRule, ExportRuleKind, ExportRules};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, px,
};

use crate::{
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
    },
};

/// Names of the operations that change export rules.
pub const EXPORT_RULES_OPERATION: &str = "Change export rules: ";

/// How many left-out files are listed before "and N more".
const LISTED: usize = 8;

pub enum ExportRulesEvent {
    Done,
}

pub struct ExportRulesDialog {
    model: Entity<RepositoryModel>,
    rules: Option<Result<ExportRules, SharedString>>,
    pattern: Entity<InputState>,
    error: Option<SharedString>,
    busy: bool,
    /// Counts loads, so an older one finishing late is dropped.
    generation: usize,
    /// The typed pattern to clear once its rule is added.
    clear_typed: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ExportRulesEvent> for ExportRulesDialog {}

/// `count` files, as a phrase.
fn files(count: usize) -> String {
    if count == 1 {
        "1 file".to_owned()
    } else {
        format!("{count} files")
    }
}

impl ExportRulesDialog {
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pattern = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("A file, folder or pattern, such as docs or *.psd")
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &model,
                window,
                |this, _, event: &RepositoryEvent, window, cx| {
                    if let RepositoryEvent::OperationFinished { name, error, .. } = event
                        && name.starts_with(EXPORT_RULES_OPERATION)
                    {
                        this.busy = false;
                        this.error.clone_from(error);
                        // A refused pattern stays, to fix.
                        if std::mem::take(&mut this.clear_typed) && error.is_none() {
                            this.pattern
                                .update(cx, |input, cx| input.set_value(String::new(), window, cx));
                        }
                        this.load(cx);
                    }
                },
            ),
            cx.subscribe_in(&pattern, window, |this, _, event, _, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.add_typed(ExportRuleKind::LeaveOut, cx);
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
        ];
        let mut this = Self {
            model,
            rules: None,
            pattern,
            error: None,
            busy: false,
            generation: 0,
            clear_typed: false,
            _subscriptions: subscriptions,
        };
        this.load(cx);
        this
    }

    #[must_use]
    pub fn rules(&self) -> Option<&ExportRules> {
        self.rules.as_ref().and_then(|rules| rules.as_ref().ok())
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.export_rules() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.rules = Some(result.map_err(|error| error.to_string().into()));
                cx.notify();
            });
        })
        .detach();
    }

    /// Adds a rule for `pattern`. It lands in `.gitattributes`, as a change
    /// to commit.
    pub fn add(&mut self, pattern: String, kind: ExportRuleKind, cx: &mut Context<Self>) {
        if self.busy || pattern.trim().is_empty() {
            return;
        }
        self.busy = true;
        self.error = None;
        let name = format!(
            "{EXPORT_RULES_OPERATION}{} {}",
            match kind {
                ExportRuleKind::LeaveOut => "leave out",
                ExportRuleKind::FillIn => "fill in",
            },
            pattern.trim()
        );
        // Not on the undo list: the change is a file in Changes, to
        // discard there.
        self.model.update(cx, |model, cx| {
            model.run_read_only(
                name,
                move |repository| repository.add_export_rule(&pattern, kind),
                cx,
            );
        });
        cx.notify();
    }

    fn add_typed(&mut self, kind: ExportRuleKind, cx: &mut Context<Self>) {
        let pattern = self.pattern.read(cx).value().to_string();
        if pattern.trim().is_empty() || self.busy {
            return;
        }
        self.clear_typed = true;
        self.add(pattern, kind, cx);
    }

    /// Takes `rule` off its `.gitattributes` line.
    pub fn remove(&mut self, rule: ExportRule, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let name = format!("{EXPORT_RULES_OPERATION}remove {}", rule.pattern);
        self.model.update(cx, |model, cx| {
            model.run_read_only(
                name,
                move |repository| repository.remove_export_rule(&rule),
                cx,
            );
        });
        cx.notify();
    }
}

impl Render for ExportRulesDialog {
    #[allow(clippy::too_many_lines)]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let heading = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(c.muted_foreground)
                .child(text)
        };
        let note = |text: String| div().text_xs().text_color(c.muted_foreground).child(text);
        let typed = !self.pattern.read(cx).value().trim().is_empty();
        let body = match &self.rules {
            None => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Reading the rules…")
                .into_any_element(),
            Some(Err(error)) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Some(Ok(rules)) => {
                let rule_rows = rules.rules.iter().enumerate().map(|(ix, rule)| {
                    let label: SharedString =
                        format!("Remove the rule for {}", rule.pattern).into();
                    let what = match rule.kind {
                        ExportRuleKind::LeaveOut => "Left out",
                        ExportRuleKind::FillIn => "Version details filled in",
                    };
                    let place = if rule.file == ".gitattributes" {
                        String::new()
                    } else {
                        format!(" · in {}", rule.file)
                    };
                    let removed = rule.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .py(px(5.))
                        .border_b_1()
                        .border_color(c.border)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_family("monospace")
                                        .truncate()
                                        .child(rule.pattern.clone()),
                                )
                                .child(note(format!("{what}{place}"))),
                        )
                        .child(
                            Button::new(("export-rules.remove", ix))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Remove")
                                .aria_label(label)
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove(removed.clone(), cx);
                                })),
                        )
                });
                let suggestions = rules.suggestions.iter().enumerate().map(|(ix, name)| {
                    let pattern = bonsai_git::literal_pattern(name);
                    Button::new(("export-rules.suggest", ix))
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label(SharedString::from(name.clone()))
                        .aria_label(SharedString::from(format!("Leave out {name}")))
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.add(pattern.clone(), ExportRuleKind::LeaveOut, cx);
                        }))
                });
                let placeholders =
                    rules
                        .placeholders
                        .iter()
                        .take(LISTED)
                        .enumerate()
                        .map(|(ix, path)| {
                            let pattern = bonsai_git::literal_pattern(path);
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_sm()
                                        .truncate()
                                        .child(path.clone()),
                                )
                                .child(
                                    Button::new(("export-rules.fill", ix))
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Sm)
                                        .label("Fill In")
                                        .aria_label(SharedString::from(format!(
                                            "Fill in version details in {path}"
                                        )))
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.add(pattern.clone(), ExportRuleKind::FillIn, cx);
                                        })),
                                )
                        });
                let mut left_out = rules
                    .left_out
                    .iter()
                    .take(LISTED)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                if rules.left_out.len() > LISTED {
                    left_out = format!("{left_out} and {} more", rules.left_out.len() - LISTED);
                }
                let summary = if rules.left_out.is_empty() {
                    format!(
                        "An export of the staged files has all {}.",
                        files(rules.files)
                    )
                } else {
                    format!(
                        "An export of the staged files has {} of {}, leaving out {left_out}.",
                        rules.files - rules.left_out.len(),
                        files(rules.files)
                    )
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(heading("RULES"))
                    .when(rules.rules.is_empty(), |this| {
                        this.child(note("No rules yet: an export has every file.".to_owned()))
                    })
                    .child(div().flex().flex_col().children(rule_rows))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.pattern).aria_label("File, folder or pattern")),
                            )
                            .child(
                                Button::new("export-rules.leave-out")
                                    .variant(ButtonVariant::Outline)
                                    .label("Leave Out")
                                    .disabled(self.busy || !typed)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.add_typed(ExportRuleKind::LeaveOut, cx);
                                    })),
                            )
                            .child(
                                Button::new("export-rules.fill-in")
                                    .variant(ButtonVariant::Outline)
                                    .label("Fill In")
                                    .disabled(self.busy || !typed)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.add_typed(ExportRuleKind::FillIn, cx);
                                    })),
                            ),
                    )
                    .when(!rules.suggestions.is_empty(), |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(note("Often left out:".to_owned()))
                                .children(suggestions),
                        )
                    })
                    .when(!rules.placeholders.is_empty(), |this| {
                        this.child(div().h(px(4.)))
                            .child(heading("FILES WITH VERSION PLACEHOLDERS"))
                            .child(note(
                                "These have a $Format:…$ placeholder that an export only fills in with a rule, such as the commit's hash or date."
                                    .to_owned(),
                            ))
                            .children(placeholders)
                    })
                    .child(div().h(px(4.)))
                    .child(heading("ONCE THESE RULES ARE COMMITTED"))
                    .when(rules.uncommitted, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(c.warning)
                                .child("Not committed yet. Export Files… and source downloads follow .gitattributes as it is in the commit being exported, so commit it first."),
                        )
                    })
                    .when(rules.skipped_links, |this| {
                        this.child(note(
                            "A .gitattributes here is a link, which Git doesn't follow, so its rules don't count.".to_owned(),
                        ))
                    })
                    .child(div().text_sm().child(summary))
                    .when(!rules.filled_in.is_empty(), |this| {
                        let mut filled = rules
                            .filled_in
                            .iter()
                            .take(LISTED)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ");
                        if rules.filled_in.len() > LISTED {
                            filled = format!("{filled} and {} more", rules.filled_in.len() - LISTED);
                        }
                        this.child(note(format!("Version details are filled in for {filled}.")))
                    })
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(dialog_title("export-rules.title", cx).child("Export Rules"))
            .child(dialog_description("export-rules.description", cx).child(
                "Choose what exported archives leave out, and which files get version details filled in. The rules are kept in .gitattributes: once it's committed, Export Files… and source downloads from GitHub, GitLab and others follow them.",
            ))
            .child(
                div()
                    .id("export-rules.body")
                    .max_h(px(440.))
                    .overflow_y_scroll()
                    .child(body),
            )
            .when_some(self.error.clone(), |column, error| {
                column.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx).child(
                    Button::new("export-rules.done")
                        .label("Done")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ExportRulesEvent::Done))),
                ),
            )
    }
}
