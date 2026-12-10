//! Learn Resolutions from Past Merges: merges each recent merge on the
//! branch again in a scratch worktree and has rerere remember how it was
//! resolved, so the same conflicts resolve themselves next time.

use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
    time::Duration,
};

use bonsai_git::{CancelToken, LEARN_FROM_MERGES, LearnProgress, LearnedResolutions};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Task, Window, div, px,
};

use crate::{
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonVariant},
        checkbox::Checkbox,
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

pub enum LearnResolutionsEvent {
    Done,
}

enum Phase {
    /// Whether rerere is on, and how many resolutions it remembers.
    Loading,
    Ready,
    Running,
    Finished(LearnedResolutions),
    Failed(SharedString),
}

pub struct LearnResolutionsDialog {
    model: Entity<RepositoryModel>,
    phase: Phase,
    /// Whether Git replays remembered resolutions here.
    enabled: bool,
    /// Turn it on before learning.
    turn_on: bool,
    remembered: usize,
    /// Why the setting couldn't be changed after learning.
    config_error: Option<SharedString>,
    progress: Arc<Mutex<Option<LearnProgress>>>,
    cancel: CancelToken,
    tasks: Vec<Task<()>>,
}

impl EventEmitter<LearnResolutionsEvent> for LearnResolutionsDialog {}

impl Drop for LearnResolutionsDialog {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// What a finished run found, in a sentence or a few.
#[must_use]
pub fn summary(learned: &LearnedResolutions) -> String {
    let mut text = if learned.merges == 0 {
        "This branch has no merges to learn from.".to_owned()
    } else if learned.conflicted == 0 && learned.failed == 0 {
        if learned.merges == 1 {
            "The merge had no conflicts, so there was nothing to learn.".to_owned()
        } else {
            format!(
                "None of the {} merges had conflicts, so there was nothing to learn.",
                learned.merges
            )
        }
    } else if learned.learned > 0 {
        format!(
            "Git now remembers {} from {}, out of {} looked at.",
            plural(learned.learned, "new resolution", "new resolutions"),
            plural(learned.taught_by, "merge", "merges"),
            plural(learned.merges, "merge", "merges"),
        )
    } else if learned.already_known > 0 && learned.left_out == 0 && learned.failed == 0 {
        "Nothing new to learn: Git already remembers how these conflicts were resolved.".to_owned()
    } else {
        "Git learned no new resolutions.".to_owned()
    };
    if learned.already_known > 0
        && (learned.learned > 0 || learned.left_out > 0 || learned.failed > 0)
    {
        let _ = write!(
            text,
            " {} already remembered.",
            if learned.already_known == 1 {
                "1 was".to_owned()
            } else {
                format!("{} were", learned.already_known)
            }
        );
    }
    if learned.left_out > 0 {
        let _ = write!(
            text,
            " {} couldn't be learned: Git remembers only text conflicts, not binary files, files deleted or renamed on one side, symlinks or submodules, or files committed with conflict markers in them.",
            plural(learned.left_out, "conflicted file", "conflicted files")
        );
    }
    if learned.failed > 0 {
        let _ = write!(
            text,
            " {} couldn't be merged again here, such as for history this clone doesn't have.",
            plural(learned.failed, "merge", "merges")
        );
    }
    text
}

impl LearnResolutionsDialog {
    pub fn new(model: Entity<RepositoryModel>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let repository = model.read(cx).repository().clone();
        let read = cx.background_spawn(async move {
            (
                repository.rerere_enabled(),
                repository.remembered_resolution_count().unwrap_or(0),
            )
        });
        let load = cx.spawn(async move |this, cx| {
            let (enabled, remembered) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.enabled = enabled;
                this.remembered = remembered;
                this.phase = Phase::Ready;
                cx.notify();
            });
        });
        Self {
            model,
            phase: Phase::Loading,
            enabled: false,
            turn_on: true,
            remembered: 0,
            config_error: None,
            progress: Arc::new(Mutex::new(None)),
            cancel: CancelToken::new(),
            tasks: vec![load],
        }
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running)
    }

    #[must_use]
    pub fn finished(&self) -> Option<&LearnedResolutions> {
        match &self.phase {
            Phase::Finished(learned) => Some(learned),
            _ => None,
        }
    }

    pub fn set_turn_on(&mut self, on: bool, cx: &mut Context<Self>) {
        self.turn_on = on;
        cx.notify();
    }

    pub fn start(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Ready) {
            return;
        }
        self.phase = Phase::Running;
        let repository = self.model.read(cx).repository().clone();
        let turn_on = self.turn_on && !self.enabled;
        let was_off = !self.enabled;
        let progress = self.progress.clone();
        let cancel = self.cancel.clone();
        let run = cx.background_spawn(async move {
            let learned = repository.learn_resolutions(
                LEARN_FROM_MERGES,
                &|step| {
                    if let Ok(mut slot) = progress.lock() {
                        *slot = Some(step);
                    }
                },
                &cancel,
            )?;
            let configured = if turn_on {
                // A remembered resolution is staged too, as Repository
                // Settings does.
                repository
                    .set_local_config("rerere.enabled", Some("true"))
                    .and_then(|()| repository.set_local_config("rerere.autoUpdate", Some("true")))
            } else if was_off && repository.rerere_enabled() {
                // With no setting, Git turns rerere on once it remembers
                // anything: it was asked to stay off.
                repository.set_local_config("rerere.enabled", Some("false"))
            } else {
                Ok(())
            };
            Ok::<_, bonsai_git::Error>((
                learned,
                repository.rerere_enabled(),
                configured
                    .err()
                    .map(|error| SharedString::from(error.to_string())),
            ))
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = run.await;
            let _ = this.update(cx, |this, cx| {
                this.phase = match result {
                    Ok((learned, enabled, config_error)) => {
                        this.enabled = enabled;
                        this.config_error = config_error;
                        Phase::Finished(learned)
                    }
                    Err(error) => Phase::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        }));
        // Redraw the count while it runs.
        self.tasks.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let running = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.is_running()
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        cx.notify();
    }
}

impl Render for LearnResolutionsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let muted = |text: String| {
            div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(text)
                .into_any_element()
        };
        let body = match &self.phase {
            Phase::Loading => muted("Checking this repository…".to_owned()),
            Phase::Ready => {
                let known = if self.remembered == 0 {
                    "Git remembers no resolutions here yet.".to_owned()
                } else {
                    format!(
                        "Git remembers {} here already.",
                        plural(self.remembered, "resolution", "resolutions")
                    )
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(muted(known))
                    .when(!self.enabled, |column| {
                        column.child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(8.))
                                .child(
                                    Checkbox::new("learn-resolutions.turn-on")
                                        .checked(self.turn_on)
                                        .aria_label("Remember conflict resolutions here")
                                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                            this.set_turn_on(*checked, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_sm()
                                                .child("Remember conflict resolutions here"),
                                        )
                                        .child(div().text_xs().text_color(c.muted_foreground).child(
                                            "It's off now, so Git won't use what it learns until it's on. When it's on, Git resolves a conflict it remembers and stages the result for you. You can change this in Repository Settings.",
                                        )),
                                ),
                        )
                    })
                    .into_any_element()
            }
            Phase::Running => {
                let step = self.progress.lock().ok().and_then(|slot| *slot);
                muted(match step {
                    _ if self.cancel.is_cancelled() => "Stopping…".to_owned(),
                    None => "Finding merges…".to_owned(),
                    Some(step) => format!(
                        "Checked {} of {}, {} learned so far…",
                        step.done,
                        plural(step.total, "merge", "merges"),
                        plural(step.learned, "resolution", "resolutions"),
                    ),
                })
            }
            Phase::Finished(learned) => {
                let mut text = summary(learned);
                if learned.cancelled {
                    text = format!("Stopped early. {text}");
                }
                if !self.enabled && learned.learned > 0 {
                    text.push_str(
                        " Turn on Remember conflict resolutions in Repository Settings to use them.",
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().text_sm().child(text))
                    .when_some(self.config_error.clone(), |column, error| {
                        column.child(div().text_xs().text_color(c.destructive).child(format!(
                            "Couldn't change Remember conflict resolutions: {error}"
                        )))
                    })
                    .into_any_element()
            }
            Phase::Failed(error) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
        };
        let footer = dialog_footer(cx);
        let footer = match self.phase {
            Phase::Loading | Phase::Ready => footer
                .child(
                    Button::new("learn-resolutions.cancel")
                        .variant(ButtonVariant::Ghost)
                        .label("Cancel")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(LearnResolutionsEvent::Done))),
                )
                .child(
                    Button::new("learn-resolutions.start")
                        .label("Learn from Merges")
                        .disabled(matches!(self.phase, Phase::Loading))
                        .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                ),
            Phase::Running => footer.child(
                Button::new("learn-resolutions.stop")
                    .variant(ButtonVariant::Outline)
                    .label("Stop")
                    .disabled(self.cancel.is_cancelled())
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            ),
            Phase::Finished(_) | Phase::Failed(_) => footer.child(
                Button::new("learn-resolutions.done")
                    .label("Done")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(LearnResolutionsEvent::Done))),
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                dialog_title("learn-resolutions.title", cx)
                    .child("Learn Resolutions from Past Merges"),
            )
            .child(dialog_description("learn-resolutions.description", cx).child(format!(
                "Bonsai merges up to the last {LEARN_FROM_MERGES} merges on this branch again in a scratch folder and, where they conflicted, has Git remember how they were resolved. When the same conflict comes back, in a rebase, cherry-pick or another merge, Git resolves it that way for you. Your files and branches aren't touched."
            )))
            .child(body)
            .child(footer)
    }
}
