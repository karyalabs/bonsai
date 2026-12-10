//! Run a Git alias: the person's own `alias.*` shortcuts, run from the
//! palette with their shell (so `!` aliases find the tools their terminal
//! does), showing what it printed.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Task, Window, div, px,
};

use crate::{
    custom_commands::{Captured, capture},
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
    },
};

pub enum RunAliasEvent {
    Done,
}

/// How much of the end of an alias's output is kept.
const OUTPUT_BYTES: u64 = 256 * 1024;

enum State {
    Ready,
    Running,
    Finished(Captured),
    Failed(SharedString),
}

pub struct RunAliasDialog {
    model: Entity<RepositoryModel>,
    name: String,
    definition: String,
    arguments: Entity<InputState>,
    state: State,
    run: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RunAliasEvent> for RunAliasDialog {}

/// The shell text that runs alias `name` with `arguments` as typed, the way
/// a terminal would: no pager or colors, and an editor that keeps what it's
/// given, since nobody can type into one here.
#[must_use]
pub fn alias_command(name: &str, arguments: &str) -> String {
    let arguments = arguments.trim();
    let mut text = format!("git --no-pager -c color.ui=never {name}");
    if !arguments.is_empty() {
        text.push(' ');
        text.push_str(arguments);
    }
    text
}

impl RunAliasDialog {
    pub fn new(
        model: Entity<RepositoryModel>,
        name: String,
        definition: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let arguments = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Arguments, as you'd type them after it")
        });
        let subscriptions = vec![
            cx.subscribe_in(&arguments, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.start(cx);
                }
            }),
        ];
        Self {
            model,
            name,
            definition,
            arguments,
            state: State::Ready,
            run: None,
            _subscriptions: subscriptions,
        }
    }

    /// Puts the cursor in the arguments.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.arguments
            .update(cx, |input, cx| input.focus(window, cx));
    }

    /// The alias's name, such as `lg`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What the last run printed and how it ended, once it has.
    #[must_use]
    pub fn finished(&self) -> Option<&Captured> {
        match &self.state {
            State::Finished(captured) => Some(captured),
            _ => None,
        }
    }

    #[must_use]
    pub fn running(&self) -> bool {
        matches!(self.state, State::Running)
    }

    /// Runs the alias with the arguments typed, then reads the repository
    /// again in case it changed something.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        let text = alias_command(&self.name, &self.arguments.read(cx).value());
        let label = format!("git {}", self.name);
        let root = self.model.read(cx).repository().root().to_path_buf();
        self.state = State::Running;
        let task = cx.background_spawn(async move {
            let env = [
                ("GIT_EDITOR", "true".to_owned()),
                ("GIT_SEQUENCE_EDITOR", "true".to_owned()),
                ("GIT_PAGER", "cat".to_owned()),
                ("PAGER", "cat".to_owned()),
                ("GIT_TERMINAL_PROMPT", "0".to_owned()),
            ];
            capture(&label, &text, &env, &root, OUTPUT_BYTES)
        });
        self.run = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(captured) => State::Finished(captured),
                    Err(error) => State::Failed(error.into()),
                };
                this.model.update(cx, RepositoryModel::refresh);
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for RunAliasDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let running = self.running();
        let status = match &self.state {
            State::Ready => None,
            State::Running => Some(("Running…".to_owned(), c.muted_foreground)),
            State::Finished(captured) if captured.success => {
                Some(("Finished.".to_owned(), c.success))
            }
            State::Finished(captured) => {
                let mut words = captured.status_words();
                // "exited with 1" → "Exited with 1."
                if let Some(first) = words.get(..1) {
                    words = first.to_uppercase() + &words[1..];
                }
                Some((format!("{words}."), c.destructive))
            }
            State::Failed(error) => Some((error.to_string(), c.destructive)),
        };
        let output = self.finished().map(|captured| {
            if captured.output.trim().is_empty() {
                div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("It printed nothing.")
                    .into_any_element()
            } else {
                div()
                    .id("run-alias.output")
                    .p(px(8.))
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .rounded(px(6.))
                    .bg(c.muted)
                    .font_family(theme.fonts.mono.clone())
                    .text_xs()
                    .children(
                        captured
                            .output
                            .lines()
                            .map(|line| div().child(line.to_owned())),
                    )
                    .into_any_element()
            }
        });
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(dialog_title("run-alias.title", cx).child(format!("git {}", self.name)))
            .child(
                dialog_description("run-alias.description", cx).child(format!(
                    "Your alias for {}. It runs in this repository with your shell, as it would in Terminal, and can't ask you anything.",
                    self.definition.trim()
                )),
            )
            .child(
                Input::new(&self.arguments)
                    .disabled(running)
                    .aria_label("Arguments"),
            )
            .when_some(status, |column, (text, color)| {
                column.child(div().text_sm().text_color(color).child(text))
            })
            .when_some(output, gpui_kit::ParentElement::child)
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("run-alias.done")
                            .label("Done")
                            .variant(ButtonVariant::Outline)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(RunAliasEvent::Done))),
                    )
                    .child(
                        Button::new("run-alias.run")
                            .label(if self.finished().is_some() {
                                "Run Again"
                            } else {
                                "Run"
                            })
                            .disabled(running)
                            .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_the_alias_with_the_arguments_typed() {
        assert_eq!(
            alias_command("lg", "  "),
            "git --no-pager -c color.ui=never lg"
        );
        assert_eq!(
            alias_command("co", " -b topic "),
            "git --no-pager -c color.ui=never co -b topic"
        );
    }
}
