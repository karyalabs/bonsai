//! Run a Git alias: the person's own `alias.*` shortcuts, run from the
//! palette with their shell (so `!` aliases find the tools their terminal
//! does), showing what it printed.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, px,
};

use bonsai_git::CancelToken;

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

/// What an alias runs with: no editor, pager or password prompt.
const QUIET: &str =
    "GIT_EDITOR=false GIT_SEQUENCE_EDITOR=false GIT_PAGER=cat PAGER=cat GIT_TERMINAL_PROMPT=0";

pub enum RunAliasEvent {
    Done,
}

/// How much of the end of an alias's output is kept.
const OUTPUT_BYTES: u64 = 256 * 1024;
/// How many of its last lines are shown.
const SHOWN_LINES: usize = 1000;
/// How much of a definition the description quotes.
const DEFINITION_CHARS: usize = 120;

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
    /// Stops the run in progress.
    cancel: Option<CancelToken>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RunAliasEvent> for RunAliasDialog {}

impl Drop for RunAliasDialog {
    /// Closing the dialog stops what it started.
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }
}

/// The shell text that runs alias `name` with `arguments` as typed, the way
/// a terminal would, but with no pager or colors, and no editor or prompt:
/// nobody can answer one here, so Git stops instead. The settings are in
/// the text so the shell's startup files can't put an editor back.
#[must_use]
pub fn alias_command(name: &str, arguments: &str) -> String {
    let arguments = arguments.trim();
    let mut text = format!("{QUIET} git --no-pager -c color.ui=never {name}");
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
            cancel: None,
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

    /// Why the last run couldn't finish, such as being stopped.
    #[must_use]
    pub fn failed(&self) -> Option<&str> {
        match &self.state {
            State::Failed(error) => Some(error),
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
        let cancel = CancelToken::new();
        self.cancel = Some(cancel.clone());
        let task = cx.background_spawn(async move {
            capture(&label, &text, &[], &root, OUTPUT_BYTES, Some(&cancel))
        });
        let model = self.model.clone();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            // Even with the dialog closed, it may have changed something.
            model.update(cx, RepositoryModel::refresh);
            let _ = this.update(cx, |this, cx| {
                this.cancel = None;
                this.state = match result {
                    Ok(captured) => State::Finished(captured),
                    Err(error) => State::Failed(error.into()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Stops the run in progress and what it started.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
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
            let lines: Vec<&str> = captured.output.lines().collect();
            let cut = captured.truncated || lines.len() > SHOWN_LINES;
            let lines = &lines[lines.len().saturating_sub(SHOWN_LINES)..];
            if captured.output.trim().is_empty() && !captured.truncated {
                div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("It printed nothing.")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .when(cut, |column| {
                        column.child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child("Showing the end of what it printed."),
                        )
                    })
                    .child(
                        div()
                            .id("run-alias.output")
                            .p(px(8.))
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .rounded(px(6.))
                            .bg(c.muted)
                            .font_family(theme.fonts.mono.clone())
                            // Output reads as printed: no ligatures turning -> into an arrow.
                            .font_features(crate::ui::plain_features())
                            .text_xs()
                            .children(lines.iter().map(|line| div().child((*line).to_owned()))),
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
                    "Your alias for {}. It runs in this repository with your shell, as it would in Terminal. Anything that would open an editor or ask you something stops instead, and closing this stops it.",
                    short_definition(&self.definition)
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
                    .child(if running {
                        Button::new("run-alias.stop")
                            .label("Stop")
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                    } else {
                        Button::new("run-alias.run")
                            .label(if self.finished().is_some() {
                                "Run Again"
                            } else {
                                "Run"
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
                    }),
            )
    }
}

/// The first line of `definition`, cut to [`DEFINITION_CHARS`].
fn short_definition(definition: &str) -> String {
    let definition = definition.trim();
    let line = definition.lines().next().unwrap_or_default();
    let more = line.chars().count() > DEFINITION_CHARS || definition.lines().nth(1).is_some();
    let mut short: String = line.chars().take(DEFINITION_CHARS).collect();
    if more {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_the_alias_with_the_arguments_typed() {
        let start = format!("{QUIET} git --no-pager -c color.ui=never");
        assert_eq!(alias_command("lg", "  "), format!("{start} lg"));
        assert_eq!(
            alias_command("co", " -b topic "),
            format!("{start} co -b topic")
        );
        assert_eq!(short_definition("log -1"), "log -1");
        assert_eq!(short_definition("!f() {\n x\n}; f"), "!f() {…");
    }
}
