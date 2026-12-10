//! Conflict Forecast: trial merges of every unmerged branch into the main
//! branch, and of each two into each other, so conflicts show up before
//! anyone merges.

use bonsai_git::{CancelToken, ConflictForecast, Forecast, Head};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    px,
};

use crate::{
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

/// The most branches checked; each two of them are merged too.
pub const FORECAST_BRANCHES: usize = 12;

pub enum ConflictForecastEvent {
    Done,
}

pub struct ConflictForecastDialog {
    model: Entity<RepositoryModel>,
    /// The main branch (or its upstream) and the name left out.
    trunk: Option<(String, String)>,
    forecast: Option<Result<ConflictForecast, SharedString>>,
    cancel: CancelToken,
}

impl EventEmitter<ConflictForecastEvent> for ConflictForecastDialog {}

/// The main branch's upstream, else the main branch (`main`, `master`,
/// `trunk` or `develop`, else the current one), with that branch's name.
fn trunk(model: &RepositoryModel) -> Option<(String, String)> {
    let snapshot = model.snapshot()?;
    let main = ["main", "master", "trunk", "develop"]
        .into_iter()
        .find_map(|name| snapshot.branches.iter().find(|b| b.name == name))
        .or_else(|| match &snapshot.head {
            Head::Branch { name, .. } => snapshot.branches.iter().find(|b| &b.name == name),
            Head::Detached { .. } => None,
        })?;
    let against = main
        .upstream
        .as_ref()
        .filter(|upstream| !upstream.gone)
        .map_or_else(|| main.name.clone(), |upstream| upstream.name.clone());
    Some((against, main.name.clone()))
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

impl ConflictForecastDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let trunk = trunk(model.read(cx));
        let mut this = Self {
            model,
            trunk,
            forecast: None,
            cancel: CancelToken::new(),
        };
        this.load(cx);
        this
    }

    #[must_use]
    pub fn forecast(&self) -> Option<&ConflictForecast> {
        self.forecast
            .as_ref()
            .and_then(|result| result.as_ref().ok())
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some((trunk, skip)) = self.trunk.clone() else {
            self.forecast = Some(Err(
                "There's no main branch to forecast against. Switch to a branch first.".into(),
            ));
            return;
        };
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.forecast = None;
        let cancel = self.cancel.clone();
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            repository.conflict_forecast(&trunk, &skip, FORECAST_BRANCHES, &cancel)
        });
        let cancel = self.cancel.clone();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if cancel.is_cancelled() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.forecast = Some(result.map_err(|error| error.to_string().into()));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn done(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        cx.emit(ConflictForecastEvent::Done);
    }
}

impl Drop for ConflictForecastDialog {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Render for ConflictForecastDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let trunk = self
            .trunk
            .as_ref()
            .map_or_else(|| "the main branch".to_owned(), |(trunk, _)| trunk.clone());
        let heading = |text: String| {
            div()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(c.muted_foreground)
                .child(text)
        };
        let row = |name: String, caption: String, verdict: String, bad: bool| {
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap(px(12.))
                .py(px(6.))
                .border_b_1()
                .border_color(c.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(name))
                        .when(!caption.is_empty(), |this| {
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
                        .flex_shrink_0()
                        .max_w(px(300.))
                        .text_xs()
                        .text_color(if bad { c.destructive } else { c.success })
                        .child(verdict),
                )
        };
        let body = match &self.forecast {
            None => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(format!("Trying merges into {trunk}…"))
                .into_any_element(),
            Some(Err(error)) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            Some(Ok(forecast)) if forecast.branches.is_empty() => div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(format!("Every branch is already in {}.", forecast.trunk))
                .into_any_element(),
            Some(Ok(forecast)) => {
                let branch_rows = forecast.branches.iter().map(|branch| {
                    let caption = match (branch.ahead, branch.behind) {
                        (ahead, 0) => format!("{ahead} ahead"),
                        (ahead, behind) => format!("{ahead} ahead, {behind} behind"),
                    };
                    let (verdict, bad) = match &branch.onto_trunk {
                        Forecast::Clean => ("Merges cleanly".to_owned(), false),
                        Forecast::Conflicts(files) => {
                            (format!("Conflicts in {}", file_list(files)), true)
                        }
                        Forecast::Unknown => ("Couldn't tell".to_owned(), true),
                    };
                    row(branch.name.clone(), caption, verdict, bad)
                });
                let pair_rows = forecast.pairs.iter().map(|pair| {
                    row(
                        format!(
                            "{} and {}",
                            forecast.branches[pair.first].name, forecast.branches[pair.second].name
                        ),
                        String::new(),
                        format!("Conflict in {}", file_list(&pair.files)),
                        true,
                    )
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(heading(format!(
                        "MERGING INTO {}",
                        forecast.trunk.to_uppercase()
                    )))
                    .child(div().flex().flex_col().children(branch_rows))
                    .child(div().h(px(6.)))
                    .child(heading("BETWEEN BRANCHES".to_owned()))
                    .when(forecast.pairs.is_empty(), |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(c.muted_foreground)
                                .child("No two of these branches conflict with each other."),
                        )
                    })
                    .child(div().flex().flex_col().children(pair_rows))
                    .when(forecast.more > 0, |this| {
                        this.child(div().text_xs().text_color(c.muted_foreground).child(
                            if forecast.more == 1 {
                                "1 branch changed longer ago wasn't checked.".to_owned()
                            } else {
                                format!(
                                    "{} branches changed longer ago weren't checked.",
                                    forecast.more
                                )
                            },
                        ))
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
                    "Tries merging each branch that isn't in {trunk} yet into it, and each two of them into each other, so you can see conflicts coming. Nothing is merged and no files change."
                )),
            )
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
                            .label("Check Again")
                            .variant(ButtonVariant::Ghost)
                            .disabled(self.forecast.is_none())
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
