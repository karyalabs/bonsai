//! Conflict Forecast: trial merges of every unmerged branch into the main
//! branch, and of each two into it together, so conflicts show up before
//! anyone merges.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bonsai_git::{CancelToken, ConflictForecast, Forecast, ForecastProgress, Head};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Task,
    Window, div, px,
};

use crate::{
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
        tooltip::text_tooltip,
    },
};

/// The most branches checked; each two of them are merged too.
pub const FORECAST_BRANCHES: usize = 12;

pub enum ConflictForecastEvent {
    Done,
    /// Opens Compare with `head` against `base`.
    Compare {
        base: String,
        head: String,
    },
}

/// What the branches are checked against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Trunk {
    /// The ref Git reads, such as `refs/remotes/origin/main`.
    pub(super) refname: String,
    /// As shown, such as `origin/main`.
    pub(super) shown: String,
    /// The main branch's own name, left out of the list.
    pub(super) local: String,
    /// Commits the local main branch has that its upstream doesn't.
    pub(super) local_ahead: u32,
}

/// The main branch's upstream, else the main branch (`main`, `master`,
/// `trunk` or `develop`, else the current one). Also the branches whose
/// remote branch is gone.
pub(super) fn trunk(model: &RepositoryModel) -> Result<(Trunk, HashSet<String>), &'static str> {
    let Some(snapshot) = model.snapshot() else {
        return Err("Bonsai is still reading this repository. Try again in a moment.");
    };
    let main = ["main", "master", "trunk", "develop"]
        .into_iter()
        .find_map(|name| snapshot.branches.iter().find(|b| b.name == name))
        .or_else(|| match &snapshot.head {
            Head::Branch { name, .. } => snapshot.branches.iter().find(|b| &b.name == name),
            Head::Detached { .. } => None,
        })
        .ok_or("There's no main branch to check against. Switch to a branch first.")?;
    let gone = snapshot
        .branches
        .iter()
        .filter(|branch| branch.upstream.as_ref().is_some_and(|u| u.gone))
        .map(|branch| branch.name.clone())
        .collect();
    let trunk = match main.upstream.as_ref().filter(|upstream| !upstream.gone) {
        Some(upstream) => Trunk {
            // A local upstream keeps its full name.
            refname: if upstream.name.starts_with("refs/") {
                upstream.name.clone()
            } else {
                format!("refs/remotes/{}", upstream.name)
            },
            shown: upstream.name.clone(),
            local: main.name.clone(),
            local_ahead: upstream.ahead,
        },
        None => Trunk {
            refname: format!("refs/heads/{}", main.name),
            shown: main.name.clone(),
            local: main.name.clone(),
            local_ahead: 0,
        },
    };
    Ok((trunk, gone))
}

/// How a verdict reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Good,
    Bad,
    Unsure,
}

/// `files` for a sentence: the first few, then how many more.
fn file_list(files: &[String]) -> String {
    const SHOWN: usize = 3;
    let shown = files
        .iter()
        .take(SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if files.len() > SHOWN {
        format!("{shown} and {} more", files.len() - SHOWN)
    } else {
        shown
    }
}

/// A finished forecast, with what it was checked against.
struct Shown {
    trunk: Trunk,
    /// Branches whose remote branch was deleted, often after a merge.
    gone: HashSet<String>,
    forecast: ConflictForecast,
}

pub struct ConflictForecastDialog {
    model: Entity<RepositoryModel>,
    /// What the running check is against.
    checking: Option<String>,
    /// The last forecast, kept while checking again.
    forecast: Option<Result<Shown, SharedString>>,
    running: bool,
    progress: Arc<Mutex<Option<ForecastProgress>>>,
    cancel: CancelToken,
    tasks: Vec<Task<()>>,
}

impl EventEmitter<ConflictForecastEvent> for ConflictForecastDialog {}

impl ConflictForecastDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            model,
            checking: None,
            forecast: None,
            running: false,
            progress: Arc::new(Mutex::new(None)),
            cancel: CancelToken::new(),
            tasks: Vec::new(),
        };
        this.load(cx);
        this
    }

    #[must_use]
    pub fn forecast(&self) -> Option<&ConflictForecast> {
        self.forecast
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|shown| &shown.forecast)
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Reads the main branch again and starts the trial merges.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.tasks.clear();
        let (trunk, gone) = match trunk(self.model.read(cx)) {
            Ok(found) => found,
            Err(error) => {
                self.forecast = Some(Err(error.into()));
                self.running = false;
                cx.notify();
                return;
            }
        };
        self.checking = Some(trunk.shown.clone());
        self.running = true;
        if let Ok(mut slot) = self.progress.lock() {
            *slot = None;
        }
        let cancel = self.cancel.clone();
        let progress = self.progress.clone();
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            repository
                .conflict_forecast(
                    &trunk.refname,
                    &trunk.local,
                    FORECAST_BRANCHES,
                    &|step| {
                        if let Ok(mut slot) = progress.lock() {
                            *slot = Some(step);
                        }
                    },
                    &cancel,
                )
                .map(|forecast| Shown {
                    trunk,
                    gone,
                    forecast,
                })
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                this.forecast = Some(result.map_err(|error| error.to_string().into()));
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
                        this.running
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn done(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        cx.emit(ConflictForecastEvent::Done);
    }

    fn compare(&mut self, base: String, head: String, cx: &mut Context<Self>) {
        self.cancel.cancel();
        cx.emit(ConflictForecastEvent::Compare { base, head });
    }
}

impl Drop for ConflictForecastDialog {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Render for ConflictForecastDialog {
    #[allow(clippy::too_many_lines)]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let checking = self
            .checking
            .clone()
            .unwrap_or_else(|| "the main branch".to_owned());
        let shown = match &self.forecast {
            Some(Ok(result)) => result.trunk.shown.clone(),
            _ => checking.clone(),
        };
        let heading = |text: &str, name: Option<&str>| {
            div()
                .flex()
                .gap(px(4.))
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(c.muted_foreground)
                .child(text.to_owned())
                .when_some(name.map(str::to_owned), |this, name| {
                    this.child(div().text_color(c.foreground).child(name))
                })
        };
        // A row: names (one per line), a caption, the verdict, and Compare.
        let row = |id: (&'static str, usize),
                   compare_id: &'static str,
                   names: Vec<String>,
                   caption: Option<String>,
                   verdict: String,
                   tip: Option<String>,
                   tone: Tone,
                   compare: (String, String),
                   cx: &mut Context<Self>| {
            let label: SharedString = format!("Compare {}", names.join(" and ")).into();
            let tip: Option<SharedString> = tip.map(Into::into);
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .py(px(6.))
                .border_b_1()
                .border_color(c.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .children(
                            names
                                .into_iter()
                                .map(|name| div().text_sm().truncate().child(name)),
                        )
                        .when_some(caption, |this, caption| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(caption),
                            )
                        }),
                )
                .child(
                    div()
                        .id(id)
                        .flex_shrink(1.)
                        .min_w_0()
                        .max_w(px(260.))
                        .text_xs()
                        .truncate()
                        .text_color(match tone {
                            Tone::Good => c.success,
                            Tone::Bad => c.destructive,
                            Tone::Unsure => c.muted_foreground,
                        })
                        .when_some(tip, |this, tip| {
                            this.tooltip(move |_, cx| text_tooltip(tip.clone(), cx))
                        })
                        .child(verdict),
                )
                .child(
                    Button::new((compare_id, id.1))
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label("Compare")
                        .aria_label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.compare(compare.0.clone(), compare.1.clone(), cx);
                        })),
                )
        };
        let progress = self.progress.lock().ok().and_then(|slot| *slot);
        let status = self.running.then(|| match progress {
            Some(ForecastProgress { done, total }) if total > 0 => {
                format!("Trying merges into {checking}… {done} of {total}")
            }
            _ => format!("Trying merges into {checking}…"),
        });
        let body = match &self.forecast {
            None => div().into_any_element(),
            Some(Err(error)) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Some(Ok(Shown { forecast, .. })) if forecast.branches.is_empty() => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(format!("Every other branch is already in {shown}."))
                .into_any_element(),
            Some(Ok(Shown {
                trunk,
                gone,
                forecast,
            })) => {
                let trunk_ref = trunk.shown.clone();
                let branch_rows: Vec<_> = forecast
                    .branches
                    .iter()
                    .enumerate()
                    .map(|(ix, branch)| {
                        let mut caption = match (branch.ahead, branch.behind) {
                            (Some(ahead), Some(0)) => format!("{ahead} ahead"),
                            (Some(ahead), Some(behind)) => {
                                format!("{ahead} ahead, {behind} behind")
                            }
                            _ => String::new(),
                        };
                        if gone.contains(&branch.name) {
                            if !caption.is_empty() {
                                caption.push_str(". ");
                            }
                            caption.push_str(
                                "Its remote branch was deleted, so it may be merged already.",
                            );
                        }
                        let (verdict, tip, tone) = match &branch.onto_trunk {
                            Forecast::Clean => ("Merges cleanly".to_owned(), None, Tone::Good),
                            Forecast::Conflicts(files) => (
                                format!("Conflicts in {}", file_list(files)),
                                Some(files.join("\n")),
                                Tone::Bad,
                            ),
                            Forecast::Unknown(why) => {
                                ("Couldn't tell".to_owned(), Some(why.clone()), Tone::Unsure)
                            }
                        };
                        row(
                            ("conflict-forecast.branch", ix),
                            "conflict-forecast.branch.compare",
                            vec![branch.name.clone()],
                            (!caption.is_empty()).then_some(caption),
                            verdict,
                            tip,
                            tone,
                            (trunk_ref.clone(), branch.name.clone()),
                            cx,
                        )
                    })
                    .collect();
                let pair_rows: Vec<_> = forecast
                    .pairs
                    .iter()
                    .enumerate()
                    .map(|(ix, pair)| {
                        let (first, second) = (
                            forecast.branches[pair.first].name.clone(),
                            forecast.branches[pair.second].name.clone(),
                        );
                        row(
                            ("conflict-forecast.pair", ix),
                            "conflict-forecast.pair.compare",
                            vec![first.clone(), second.clone()],
                            None,
                            format!("Conflicts in {}", file_list(&pair.files)),
                            Some(pair.files.join("\n")),
                            Tone::Bad,
                            (first, second),
                            cx,
                        )
                    })
                    .collect();
                let some_conflict = forecast
                    .branches
                    .iter()
                    .any(|branch| !matches!(branch.onto_trunk, Forecast::Clean));
                let mut notes = Vec::new();
                let clean = forecast
                    .branches
                    .iter()
                    .filter(|branch| branch.onto_trunk == Forecast::Clean)
                    .count();
                if clean > 1 && forecast.pairs.is_empty() && forecast.pairs_unknown == 0 {
                    notes.push(format!(
                        "No two of these branches conflict once both are in {shown}."
                    ));
                }
                if forecast.pairs_unknown > 0 {
                    notes.push(if forecast.pairs_unknown == 1 {
                        "1 pair couldn't be checked.".to_owned()
                    } else {
                        format!("{} pairs couldn't be checked.", forecast.pairs_unknown)
                    });
                }
                if some_conflict {
                    notes.push(format!(
                        "Branches that don't merge cleanly into {shown} are left out here."
                    ));
                }
                let more = (forecast.more > 0).then(|| {
                    if forecast.more == 1 {
                        "1 branch changed longer ago wasn't checked.".to_owned()
                    } else {
                        format!(
                            "{} branches changed longer ago weren't checked.",
                            forecast.more
                        )
                    }
                });
                let ahead = (trunk.local_ahead > 0).then(|| {
                    format!(
                        "{} has {} not pushed to {}, so branches merged into it may show here.",
                        trunk.local,
                        if trunk.local_ahead == 1 {
                            "1 commit".to_owned()
                        } else {
                            format!("{} commits", trunk.local_ahead)
                        },
                        trunk.shown
                    )
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(heading("MERGING INTO", Some(&shown)))
                    .child(div().flex().flex_col().children(branch_rows))
                    .children(
                        more.into_iter()
                            .chain(ahead)
                            .map(|note| div().text_xs().text_color(c.muted_foreground).child(note)),
                    )
                    .when(forecast.branches.len() > 1, |this| {
                        this.child(div().h(px(6.)))
                            .child(heading("LANDING TWO BRANCHES", None))
                            .child(div().flex().flex_col().children(pair_rows))
                            .children(notes.into_iter().map(|note| {
                                div().text_xs().text_color(c.muted_foreground).child(note)
                            }))
                    })
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(dialog_title("conflict-forecast.title", cx).child("Conflict Forecast"))
            .child(
                dialog_description("conflict-forecast.description", cx).child(format!(
                    "Trial-merges each branch not yet in {shown} into it, and checks whether any two that merge cleanly would conflict once both are in. Nothing is merged and no files change."
                )),
            )
            .when_some(status, |this, status| {
                this.child(div().text_sm().text_color(c.muted_foreground).child(status))
            })
            .child(
                div()
                    .id("conflict-forecast.body")
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("conflict-forecast.again")
                            .label("Refresh")
                            .variant(ButtonVariant::Ghost)
                            .disabled(self.running)
                            .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                    )
                    .child(
                        Button::new("conflict-forecast.done")
                            .label("Done")
                            .on_click(cx.listener(|this, _, _, cx| this.done(cx))),
                    ),
            )
    }
}
