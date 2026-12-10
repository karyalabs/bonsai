//! Check Hooks: tries each hook the way Git runs it, and finds the usual
//! reason one passes in Terminal but fails in Bonsai: a Mac app starts with
//! a shorter `PATH` than a login shell, so `npx`, `node` or `pre-commit`
//! from Homebrew, nvm or pyenv aren't found.

use std::ffi::OsString;
use std::path::PathBuf;

use bonsai_git::{CancelToken, Hook, HookTrial, TRIABLE_HOOKS};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    px,
};

use crate::{
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        switch::Switch,
        theme::UiTheme,
    },
};

pub enum HookDoctorEvent {
    Done,
}

/// How many of a hook's last output lines are shown.
const SHOWN_LINES: usize = 40;

/// A hook's last try.
enum Trial {
    Running(CancelToken),
    Done(HookTrial),
    Stopped,
    Failed(SharedString),
}

pub struct HookDoctorDialog {
    model: Entity<RepositoryModel>,
    hooks: Option<Result<Vec<Hook>, SharedString>>,
    trials: Vec<(String, Trial)>,
    shell_path: ShellPath,
    save_error: Option<SharedString>,
}

/// The login shell's `PATH`, as far as Bonsai has read it.
enum ShellPath {
    Reading,
    Unreadable,
    Read(OsString),
}

impl ShellPath {
    fn get(&self) -> Option<&OsString> {
        match self {
            Self::Read(path) => Some(path),
            Self::Reading | Self::Unreadable => None,
        }
    }
}

impl EventEmitter<HookDoctorEvent> for HookDoctorDialog {}

// Closing the dialog leaves hooks being tried to finish: stopping one
// midway could leave what it set aside, such as unstaged changes, there.

impl HookDoctorDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let repository = model.read(cx).repository().clone();
        let hooks = cx.background_spawn(async move { repository.hooks() });
        cx.spawn(async move |this, cx| {
            let hooks = hooks.await;
            let _ = this.update(cx, |this, cx| {
                this.hooks = Some(hooks.map_err(|error| error.to_string().into()));
                cx.notify();
            });
        })
        .detach();
        // Reading the shell's PATH runs the person's startup files: slow.
        let path = cx.background_spawn(async move { crate::custom_commands::shell_path() });
        cx.spawn(async move |this, cx| {
            let path = path.await;
            let _ = this.update(cx, |this, cx| {
                // Startup may have failed to read it where this succeeded.
                let git = this.model.read(cx).repository().git().clone();
                if let Some(path) = &path
                    && crate::settings::get(cx).git_uses_shell_path
                    && git.path().is_none()
                {
                    git.use_path(Some(path.clone()));
                }
                this.shell_path = path.map_or(ShellPath::Unreadable, ShellPath::Read);
                cx.notify();
            });
        })
        .detach();
        Self {
            model,
            hooks: None,
            trials: Vec::new(),
            shell_path: ShellPath::Reading,
            save_error: None,
        }
    }

    /// The hooks found, once read.
    #[must_use]
    pub fn hooks(&self) -> &[Hook] {
        match &self.hooks {
            Some(Ok(hooks)) => hooks,
            _ => &[],
        }
    }

    /// The last try of hook `name`, once it has finished.
    #[must_use]
    pub fn trial(&self, name: &str) -> Option<&HookTrial> {
        self.trials.iter().find_map(|(hook, trial)| match trial {
            Trial::Done(done) if hook == name => Some(done),
            _ => None,
        })
    }

    /// Whether any hook is being tried.
    #[must_use]
    pub fn trying(&self) -> bool {
        self.trials
            .iter()
            .any(|(_, trial)| matches!(trial, Trial::Running(_)))
    }

    /// The folders the shell's `PATH` has and Git's here lacks.
    fn missing_folders(&self, cx: &gpui_kit::App) -> Vec<PathBuf> {
        let Some(shell) = self.shell_path.get() else {
            return Vec::new();
        };
        let git = self.model.read(cx).repository().git().clone();
        let have = git
            .path()
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        crate::custom_commands::missing_folders(&have, shell)
    }

    /// Runs hook `name` as Git would.
    pub fn try_hook(&mut self, name: &str, cx: &mut Context<Self>) {
        let cancel = CancelToken::new();
        self.trials.retain(|(hook, _)| hook != name);
        self.trials
            .push((name.to_owned(), Trial::Running(cancel.clone())));
        let repository = self.model.read(cx).repository().clone();
        let hook = name.to_owned();
        let task = cx.background_spawn(async move { repository.try_hook(&hook, Some(cancel)) });
        let name = name.to_owned();
        let model = self.model.clone();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            // A hook may have changed files, such as a formatter.
            model.update(cx, RepositoryModel::refresh);
            let _ = this.update(cx, |this, cx| {
                if let Some((_, trial)) = this.trials.iter_mut().find(|(hook, _)| *hook == name) {
                    *trial = match result {
                        Ok(done) => Trial::Done(done),
                        Err(bonsai_git::Error::Cancelled) => Trial::Stopped,
                        Err(error) => Trial::Failed(error.to_string().into()),
                    };
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Gives Git the shell's `PATH` from now on (or Bonsai's own), and
    /// remembers the choice.
    pub fn use_shell_path(&mut self, on: bool, cx: &mut Context<Self>) {
        let path = if on {
            self.shell_path.get().cloned()
        } else {
            None
        };
        if on && path.is_none() {
            return;
        }
        self.model.read(cx).repository().git().use_path(path);
        self.save_error = crate::settings::update(cx, |settings| {
            settings.git_uses_shell_path = on;
        })
        .err()
        .map(|error| format!("Bonsai couldn't save this choice: {error}").into());
        // What failed for want of a program is worth trying again.
        let again: Vec<String> = self
            .trials
            .iter()
            .filter(|(_, trial)| matches!(trial, Trial::Done(done) if done.missing_program()))
            .map(|(hook, _)| hook.clone())
            .collect();
        for hook in again {
            self.try_hook(&hook, cx);
        }
        cx.notify();
    }

    fn render_hook(&self, hook: &Hook, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let name = hook.name.clone();
        let triable = TRIABLE_HOOKS.contains(&hook.name.as_str());
        let trial = self
            .trials
            .iter()
            .find(|(hook, _)| *hook == name)
            .map(|(_, trial)| trial);
        let running = matches!(trial, Some(Trial::Running(_)));
        let (status, color): (String, gpui_kit::Rgba) = match trial {
            _ if !hook.enabled => ("Off: Git skips it".into(), c.muted_foreground),
            None if triable => (String::new(), c.muted_foreground),
            None => (
                bonsai_git::needs_real(&hook.name)
                    .trim_end_matches('.')
                    .into(),
                c.muted_foreground,
            ),
            Some(Trial::Running(_)) => ("Running…".into(), c.muted_foreground),
            Some(Trial::Done(done)) if done.success => {
                (format!("Passed in {}", seconds(done.took)), c.success)
            }
            Some(Trial::Done(done)) => (
                done.code.map_or_else(
                    || "Ended by a signal".to_owned(),
                    |code| format!("Failed with exit code {code}"),
                ),
                c.destructive,
            ),
            Some(Trial::Stopped) => ("Stopped".into(), c.muted_foreground),
            Some(Trial::Failed(error)) => (error.to_string(), c.destructive),
        };
        let output = match trial {
            Some(Trial::Done(done)) if !done.output.trim().is_empty() => {
                let lines: Vec<&str> = done.output.lines().collect();
                let lines = lines[lines.len().saturating_sub(SHOWN_LINES)..].to_vec();
                Some(
                    div()
                        .id(SharedString::from(format!("hook-doctor.output.{name}")))
                        .p(px(8.))
                        .max_h(px(200.))
                        .overflow_y_scroll()
                        .rounded(px(6.))
                        .bg(c.muted)
                        .font_family(theme.fonts.mono.clone())
                        .font_features(crate::ui::plain_features())
                        .text_xs()
                        .children(lines.into_iter().map(|line| div().child(line.to_owned()))),
                )
            }
            _ => None,
        };
        let hint = match trial {
            Some(Trial::Done(done)) if done.missing_program() => {
                Some(if self.model.read(cx).repository().git().path().is_some() {
                    "A program it runs wasn't found, even with your shell's PATH."
                } else {
                    "A program it runs wasn't found. If it passes in Terminal, Git in Bonsai needs your shell's PATH: turn on Use my shell's PATH above."
                })
            }
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .py(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_family(theme.fonts.mono.clone())
                                    .child(name.clone()),
                            )
                            .when(!status.is_empty(), |column| {
                                column.child(div().text_xs().text_color(color).child(status))
                            }),
                    )
                    .when(hook.enabled && triable, |row| {
                        let label = if running {
                            "Stop"
                        } else if trial.is_some() {
                            "Try Again"
                        } else {
                            "Try"
                        };
                        let hook_name = name.clone();
                        // One hook at a time: they can share the index.
                        let busy = !running && self.trying();
                        row.child(
                            Button::new(SharedString::from(format!("hook-doctor.try.{name}")))
                                .label(label)
                                .disabled(busy)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let running =
                                        this.trials.iter().find_map(|(hook, trial)| match trial {
                                            Trial::Running(cancel) if *hook == hook_name => {
                                                Some(cancel.clone())
                                            }
                                            _ => None,
                                        });
                                    match running {
                                        Some(cancel) => cancel.cancel(),
                                        None => this.try_hook(&hook_name, cx),
                                    }
                                })),
                        )
                    }),
            )
            .when_some(hint, |column, hint| {
                column.child(div().text_xs().text_color(c.warning).child(hint))
            })
            .when_some(output, gpui_kit::ParentElement::child)
    }
}

/// `1.2 s`.
fn seconds(took: std::time::Duration) -> String {
    format!("{:.1} s", took.as_secs_f64())
}

impl Render for HookDoctorDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        // What Git really uses, which the setting only asks for.
        let on = self.model.read(cx).repository().git().path().is_some();
        let missing = self.missing_folders(cx);
        let path_text: String = match &self.shell_path {
            ShellPath::Reading => "Reading your shell's PATH…".into(),
            ShellPath::Unreadable => {
                "Bonsai couldn't read your shell's PATH. It reads it from zsh or bash.".into()
            }
            ShellPath::Read(_) if on => "Git and its hooks in Bonsai use your shell's PATH.".into(),
            ShellPath::Read(_) if missing.is_empty() => {
                "Git in Bonsai already finds everything your shell's PATH has.".into()
            }
            ShellPath::Read(_) => {
                let shown: Vec<String> = missing
                    .iter()
                    .take(4)
                    .map(|folder| super::only_here::home_relative(folder))
                    .collect();
                let more = missing.len().saturating_sub(shown.len());
                format!(
                    "Git in Bonsai can't see {} that your shell has{}.",
                    shown.join(", "),
                    if more > 0 {
                        format!(", and {more} more")
                    } else {
                        String::new()
                    }
                )
            }
        };
        let can_switch = self.shell_path.get().is_some();
        let body = match &self.hooks {
            None => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Looking for hooks…")
                .into_any_element(),
            Some(Err(error)) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Some(Ok(hooks)) if hooks.is_empty() => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child("This repository has no hooks.")
                .into_any_element(),
            Some(Ok(hooks)) => {
                let hooks = hooks.clone();
                div()
                    .id("hook-doctor.list")
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(
                        hooks
                            .iter()
                            .map(|hook| self.render_hook(hook, cx).into_any_element()),
                    )
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(dialog_title("hook-doctor.title", cx).child("Check Hooks"))
            .child(dialog_description("hook-doctor.description", cx).child(
                "Try each hook the way Git runs it before a commit or push. Hooks run for real, so one that formats files changes them.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_sm().child("Use my shell's PATH"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(path_text),
                            )
                            .when_some(self.save_error.clone(), |column, error| {
                                column.child(
                                    div().text_xs().text_color(c.destructive).child(error),
                                )
                            }),
                    )
                    .child(
                        Switch::new("hook-doctor.shell-path")
                            .checked(on)
                            .disabled(!can_switch && !on)
                            .aria_label("Use my shell's PATH for Git and its hooks")
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.use_shell_path(*checked, cx);
                            })),
                    ),
            )
            .child(body)
            .child(
                dialog_footer(cx).child(
                    Button::new("hook-doctor.done")
                        .label("Done")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(HookDoctorEvent::Done))),
                ),
            )
    }
}
