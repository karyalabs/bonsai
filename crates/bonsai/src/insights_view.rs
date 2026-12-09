//! The Insights view: who works on the current branch, when, and on what.
//! The list pane holds the numbers, contributors and most-changed files;
//! the detail pane holds a year of activity, commits over time and the
//! hours commits happen in. Every row and cell opens the matching commits
//! in History.

// Calendar math and chart geometry work on small counts and dates, where
// these casts are exact.
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::collections::HashMap;

use bonsai_git::{Insights, civil_from_days};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Rgba, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    avatar::avatar,
    history::path_search,
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
        tooltip::text_tooltip,
    },
};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
/// Weeks the activity calendar shows.
const WEEKS: i32 = 53;
const TOP_AUTHORS: usize = 25;
const TOP_FILES: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InsightsEvent {
    /// Show History searched for this.
    Search(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Period {
    Month,
    #[default]
    Year,
    All,
}

impl Period {
    const ALL: [Self; 3] = [Self::Month, Self::Year, Self::All];

    /// The period's place in [`Period::ALL`].
    fn index(self) -> usize {
        match self {
            Self::Month => 0,
            Self::Year => 1,
            Self::All => 2,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Month => "month",
            Self::Year => "year",
            Self::All => "all",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "month" => Self::Month,
            "all" => Self::All,
            _ => Self::Year,
        }
    }

    /// The first day the period covers, or `None` for all time.
    fn start(self, today: i32) -> Option<i32> {
        match self {
            Self::Month => Some(today - 29),
            Self::Year => Some(today - 364),
            Self::All => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Idle,
    Loading,
    Ready,
    Failed(SharedString),
}

/// A bar in the commits-over-time chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bar {
    pub label: String,
    pub tooltip: String,
    pub count: u32,
    pub search: String,
}

/// The numbers the view shows for one period, worked out once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub commits: usize,
    pub contributors: usize,
    pub active_days: usize,
    /// (author, commits), most first.
    pub authors: Vec<(u32, u32)>,
    /// (path, commits that changed it), most first.
    pub files: Vec<(u32, u32)>,
    /// Whether `files` counts only the newest commits.
    pub files_partial: bool,
    /// Commits by weekday (0 is Monday) and hour.
    pub punch: [[u32; 24]; 7],
    pub bars: Vec<Bar>,
    /// Commits per day for the activity calendar, from `calendar_start`.
    pub calendar: Vec<u32>,
    pub calendar_start: i32,
}

fn date_text(day: i32) -> String {
    let (year, month, d) = civil_from_days(day);
    format!("{year:04}-{month:02}-{d:02}")
}

fn long_date(day: i32) -> String {
    let (year, month, d) = civil_from_days(day);
    format!("{} {d}, {year}", MONTHS[month as usize - 1])
}

/// Day 0 (1970-01-01) was a Thursday; 0 is Monday.
fn weekday(day: i32) -> i32 {
    (day + 3).rem_euclid(7)
}

/// History's search for commits from `first` through `last`.
fn day_range_search(first: i32, last: i32) -> String {
    format!(
        "since:\"{} 00:00\" until:\"{} 23:59:59\"",
        date_text(first),
        date_text(last)
    )
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", group_digits(count))
    }
}

fn group_digits(n: usize) -> String {
    let text = n.to_string();
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i > 0 && (text.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Works out what the view shows for `period`.
#[must_use]
pub fn summarize(insights: &Insights, period: Period) -> Summary {
    let today = insights.today;
    let start = period.start(today);
    let in_period = |day: i32| start.is_none_or(|start| day >= start) && day <= today;
    let mut summary = Summary::default();
    let mut authors: HashMap<u32, u32> = HashMap::new();
    let mut days = std::collections::HashSet::new();
    for commit in insights.commits.iter().filter(|c| in_period(c.day)) {
        summary.commits += 1;
        *authors.entry(commit.author).or_default() += 1;
        days.insert(commit.day);
        summary.punch[usize::from(commit.weekday)][usize::from(commit.hour)] += 1;
    }
    summary.contributors = authors.len();
    summary.active_days = days.len();
    let mut authors: Vec<(u32, u32)> = authors.into_iter().collect();
    authors.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    authors.truncate(TOP_AUTHORS);
    summary.authors = authors;

    let mut files: HashMap<u32, u32> = HashMap::new();
    for commit in insights.churn.iter().filter(|c| in_period(c.day)) {
        for path in &commit.paths {
            *files.entry(*path).or_default() += 1;
        }
    }
    let mut files: Vec<(u32, u32)> = files.into_iter().collect();
    files.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    files.truncate(TOP_FILES);
    summary.files = files;
    // The churn list stops at the newest commits; say so when the period
    // reaches past them.
    let oldest_read = insights.churn.last().map(|c| c.day);
    summary.files_partial = insights.churn_truncated
        && match (start, oldest_read) {
            (None, _) => true,
            (Some(start), Some(oldest)) => oldest > start,
            (Some(_), None) => false,
        };

    summary.bars = bars(insights, period);

    // The calendar ends with this week and starts on a Monday.
    let calendar_start = today - weekday(today) - (WEEKS - 1) * 7;
    let mut calendar = vec![0_u32; usize::try_from(today - calendar_start + 1).unwrap_or(0)];
    for commit in &insights.commits {
        if let Ok(ix) = usize::try_from(commit.day - calendar_start)
            && let Some(cell) = calendar.get_mut(ix)
        {
            *cell += 1;
        }
    }
    summary.calendar = calendar;
    summary.calendar_start = calendar_start;
    summary
}

/// Commits over time: by day for a month, by month for a year, and by
/// month or year for all time.
fn bars(insights: &Insights, period: Period) -> Vec<Bar> {
    let today = insights.today;
    match period {
        Period::Month => {
            let mut per_day = [0_usize; 30];
            for commit in &insights.commits {
                if let Ok(ix) = usize::try_from(commit.day - (today - 29))
                    && let Some(slot) = per_day.get_mut(ix)
                {
                    *slot += 1;
                }
            }
            (today - 29..=today)
                .map(|day| {
                    let count = per_day[usize::try_from(day - (today - 29)).unwrap_or(0)];
                    let (_, month, d) = civil_from_days(day);
                    Bar {
                        label: if d == 1 {
                            MONTHS[month as usize - 1].to_owned()
                        } else {
                            d.to_string()
                        },
                        tooltip: format!(
                            "{}: {}",
                            long_date(day),
                            plural(count, "commit", "commits")
                        ),
                        count: u32::try_from(count).unwrap_or(u32::MAX),
                        search: day_range_search(day, day),
                    }
                })
                .collect()
        }
        Period::Year | Period::All => {
            let (this_year, this_month, _) = civil_from_days(today);
            let first = match period {
                Period::Year => {
                    let back = this_year * 12 + this_month as i32 - 1 - 11;
                    (back.div_euclid(12), back.rem_euclid(12) as u32 + 1)
                }
                _ => insights
                    .commits
                    .last()
                    .map_or((this_year, this_month), |c| {
                        let (y, m, _) = civil_from_days(c.day);
                        (y, m)
                    }),
            };
            let span = (this_year - first.0) * 12 + this_month as i32 - first.1 as i32 + 1;
            let mut counts: HashMap<(i32, u32), u32> = HashMap::new();
            let by_year = span > 48;
            for commit in &insights.commits {
                let (y, m, _) = civil_from_days(commit.day);
                let key = if by_year { (y, 1) } else { (y, m) };
                *counts.entry(key).or_default() += 1;
            }
            if by_year {
                (first.0..=this_year)
                    .map(|year| {
                        let count = counts.get(&(year, 1)).copied().unwrap_or(0);
                        Bar {
                            label: year.to_string(),
                            tooltip: format!(
                                "{year}: {}",
                                plural(count as usize, "commit", "commits")
                            ),
                            count,
                            search: format!(
                                "since:\"{year}-01-01 00:00\" until:\"{year}-12-31 23:59:59\""
                            ),
                        }
                    })
                    .collect()
            } else {
                (0..span.max(1))
                    .map(|i| {
                        let ix = first.0 * 12 + first.1 as i32 - 1 + i;
                        let (year, month) = (ix.div_euclid(12), ix.rem_euclid(12) as u32 + 1);
                        let count = counts.get(&(year, month)).copied().unwrap_or(0);
                        let name = MONTHS[month as usize - 1];
                        let first_day = bonsai_git::days_from_civil(year, month, 1);
                        let next = if month == 12 {
                            bonsai_git::days_from_civil(year + 1, 1, 1)
                        } else {
                            bonsai_git::days_from_civil(year, month + 1, 1)
                        };
                        Bar {
                            // A run of more than a year names each January
                            // by its year.
                            label: if month == 1 && span > 12 {
                                year.to_string()
                            } else {
                                name.to_owned()
                            },
                            tooltip: format!(
                                "{name} {year}: {}",
                                plural(count as usize, "commit", "commits")
                            ),
                            count,
                            search: day_range_search(first_day, next - 1),
                        }
                    })
                    .collect()
            }
        }
    }
}

pub struct InsightsView {
    model: Entity<RepositoryModel>,
    insights: Option<Insights>,
    /// Each period's numbers, in [`Period::ALL`] order. Summarizing reads
    /// every commit, so the load works out all three in the background and
    /// switching periods is only a lookup.
    summaries: [Summary; 3],
    period: Period,
    status: Status,
    active: bool,
    stale: bool,
    load: Option<Task<()>>,
    _model: Subscription,
}

impl EventEmitter<InsightsEvent> for InsightsView {}

impl InsightsView {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            // New commits change the numbers; edits in the work tree don't.
            if matches!(event, RepositoryEvent::OperationFinished { .. }) {
                this.stale = true;
                if this.active {
                    this.load(cx);
                }
            }
        });
        Self {
            model,
            insights: None,
            summaries: Default::default(),
            period: Period::default(),
            status: Status::Idle,
            active: false,
            stale: true,
            load: None,
            _model: subscription,
        }
    }

    /// Called when the view is shown: reads the history if it changed.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.active = true;
        if self.stale {
            self.load(cx);
        }
    }

    pub fn deactivate(&mut self) {
        self.active = false;
    }

    #[must_use]
    pub fn summary(&self) -> &Summary {
        &self.summaries[self.period.index()]
    }

    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.status == Status::Ready
    }

    pub fn set_period(&mut self, period: Period, cx: &mut Context<Self>) {
        if self.period == period {
            return;
        }
        self.period = period;
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.stale = false;
        if self.status == Status::Idle {
            self.status = Status::Loading;
        }
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            repository.insights().map(|insights| {
                let summaries = Period::ALL.map(|period| summarize(&insights, period));
                (insights, summaries)
            })
        });
        self.load = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((insights, summaries)) => {
                        this.summaries = summaries;
                        this.insights = Some(insights);
                        this.status = Status::Ready;
                    }
                    Err(error) => this.status = Status::Failed(error.to_string().into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn search(&mut self, text: String, cx: &mut Context<Self>) {
        cx.emit(InsightsEvent::Search(text));
    }

    fn branch_name(&self, cx: &App) -> Option<String> {
        if let bonsai_git::Head::Branch { name, .. } = &self.model.read(cx).snapshot()?.head {
            Some(name.clone())
        } else {
            None
        }
    }

    fn render_message(
        icon: LucideIcon,
        title: String,
        detail: Option<&'static str>,
        theme: &UiTheme,
    ) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .px(px(24.))
            .py(px(48.))
            .child(lucide(icon).size(px(22.)).text_color(c.muted_foreground))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(title),
            )
            .when_some(detail, |this, detail| {
                this.child(
                    div()
                        .max_w(px(300.))
                        .text_center()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(detail),
                )
            })
            .into_any_element()
    }

    /// What to show instead of the numbers, if anything.
    fn placeholder(&self, theme: &UiTheme) -> Option<gpui_kit::AnyElement> {
        match &self.status {
            Status::Idle | Status::Loading => Some(Self::render_message(
                LucideIcon::ChartColumn,
                "Reading the history…".to_owned(),
                None,
                theme,
            )),
            Status::Failed(error) => Some(Self::render_message(
                LucideIcon::TriangleExclamationPoint,
                error.to_string(),
                None,
                theme,
            )),
            Status::Ready if self.insights.as_ref().is_none_or(|i| i.commits.is_empty()) => {
                Some(Self::render_message(
                    LucideIcon::ChartColumn,
                    "No commits yet".to_owned(),
                    Some("Commit something and Insights shows who works here, when, and on what."),
                    theme,
                ))
            }
            Status::Ready => None,
        }
    }

    fn section_title(title: &str, detail: Option<String>, theme: &UiTheme) -> gpui_kit::Div {
        let c = &theme.colors;
        div()
            .flex()
            .items_baseline()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(c.muted_foreground)
                    .child(title.to_owned()),
            )
            .when_some(detail, |this, detail| {
                this.child(div().text_xs().text_color(c.muted_foreground).child(detail))
            })
    }

    /// A row with a label, a count and a bar showing its share of `max`.
    #[allow(clippy::too_many_arguments)]
    fn ranked_row(
        id: SharedString,
        leading: Option<gpui_kit::AnyElement>,
        label: String,
        sublabel: Option<String>,
        count: u32,
        max: u32,
        tooltip: &'static str,
        theme: &UiTheme,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let c = &theme.colors;
        let share = if max == 0 {
            0.
        } else {
            count as f32 / max as f32
        };
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(8.))
            .py(px(5.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(c.muted))
            .tooltip(move |_, cx| text_tooltip(tooltip.into(), cx))
            .when_some(leading, gpui_kit::ParentElement::child)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(6.))
                            .child(div().min_w_0().truncate().text_sm().child(label))
                            .when_some(sublabel, |this, sub| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child(sub),
                                )
                            }),
                    )
                    .child(
                        div().h(px(4.)).w_full().rounded(px(2.)).bg(c.muted).child(
                            div()
                                .h_full()
                                .rounded(px(2.))
                                .bg(c.success)
                                .w(gpui_kit::relative(share.max(0.01))),
                        ),
                    ),
            )
            .child(
                div()
                    .w(px(44.))
                    .flex_none()
                    .text_right()
                    .text_xs()
                    .font_family(theme.fonts.mono.clone())
                    .text_color(c.muted_foreground)
                    .child(group_digits(count as usize)),
            )
    }

    /// The list pane: period, totals, contributors and most-changed files.
    fn render_list(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let s = self.summary();
        let Some(insights) = &self.insights else {
            return div().into_any_element();
        };
        let tile = |value: String, label: &str| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .p(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(c.border)
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(value),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(label.to_owned()),
                )
        };
        let since = match self.period {
            Period::All => insights
                .commits
                .last()
                .map(|c| format!("since {}", long_date(c.day))),
            Period::Year => Some("in the last 12 months".to_owned()),
            Period::Month => Some("in the last 30 days".to_owned()),
        };
        let max_author = s.authors.first().map_or(0, |a| a.1);
        let dark = theme.mode == crate::ui::theme::ThemeMode::Dark;
        let mut authors = div().flex().flex_col();
        for (rank, (author, count)) in s.authors.iter().enumerate() {
            let Some(person) = insights.authors.get(*author as usize) else {
                continue;
            };
            let search = format!("author:\"{}\"", person.name);
            authors = authors.child(
                Self::ranked_row(
                    SharedString::from(format!("insights.author.{rank}")),
                    Some(avatar(&person.name, &person.email, px(24.), dark).into_any_element()),
                    person.name.clone(),
                    None,
                    *count,
                    max_author,
                    "Show their commits in History",
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.search(search.clone(), cx))),
            );
        }
        let max_file = s.files.first().map_or(0, |f| f.1);
        let mut files = div().flex().flex_col();
        for (rank, (path, count)) in s.files.iter().enumerate() {
            let Some(path) = insights.paths.get(*path as usize) else {
                continue;
            };
            let search = path_search(path);
            let text = path.to_string_lossy();
            let (folder, name) = match text.rsplit_once('/') {
                Some((folder, name)) => (Some(folder.to_owned()), name.to_owned()),
                None => (None, text.into_owned()),
            };
            files = files.child(
                Self::ranked_row(
                    SharedString::from(format!("insights.file.{rank}")),
                    Some(
                        lucide(crate::file_icon::file_icon(path))
                            .size(px(16.))
                            .text_color(c.muted_foreground)
                            .into_any_element(),
                    ),
                    name,
                    folder,
                    *count,
                    max_file,
                    "Show commits that changed it in History",
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.search(search.clone(), cx))),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(tile(group_digits(s.commits), "commits"))
                            .child(tile(group_digits(s.contributors), "contributors"))
                            .child(tile(group_digits(s.active_days), "active days")),
                    )
                    .when_some(since, |this, since| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(format!(
                                    "Commits on this branch {since}, not counting merges."
                                )),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(Self::section_title(
                        "Contributors",
                        (s.contributors > s.authors.len())
                            .then(|| format!("top {} of {}", s.authors.len(), s.contributors)),
                        theme,
                    ))
                    .child(authors),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(Self::section_title(
                        "Most changed files",
                        s.files_partial.then(|| {
                            format!(
                                "in the newest {} commits",
                                group_digits(bonsai_git::CHURN_LIMIT)
                            )
                        }),
                        theme,
                    ))
                    .child(files),
            )
            .into_any_element()
    }

    /// The color of a calendar or punch-card cell: one hue, darker for more.
    fn heat(count: u32, max: u32, theme: &UiTheme) -> Rgba {
        let c = &theme.colors;
        if count == 0 || max == 0 {
            return c.muted;
        }
        let share = count as f32 / max as f32;
        let alpha = if share > 0.75 {
            1.
        } else if share > 0.5 {
            0.75
        } else if share > 0.25 {
            0.5
        } else {
            0.28
        };
        c.success.opacity(alpha)
    }

    fn render_calendar(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let s = self.summary();
        let max = s.calendar.iter().copied().max().unwrap_or(0);
        let total: u32 = s.calendar.iter().sum();
        let gap = px(2.);
        let label_width = px(30.);
        // Rows are weekdays and columns weeks; cells share the width and
        // stay square.
        let mut months = div()
            .flex()
            .gap(gap)
            .h(px(14.))
            .child(div().w(label_width).flex_none());
        for week in 0..WEEKS {
            let (_, month, d) = civil_from_days(s.calendar_start + week * 7);
            months = months.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .whitespace_nowrap()
                    .text_color(c.muted_foreground)
                    .when(d <= 7 && week < WEEKS - 2, |this| {
                        this.child(MONTHS[month as usize - 1])
                    }),
            );
        }
        let mut grid = div().flex().flex_col().gap(gap).child(months);
        for weekday in 0..7 {
            let mut row = div().flex().items_center().gap(gap).child(
                div()
                    .w(label_width)
                    .flex_none()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .when(weekday % 2 == 0, |this| {
                        this.child(WEEKDAYS[weekday as usize])
                    }),
            );
            for week in 0..WEEKS {
                let day = s.calendar_start + week * 7 + weekday;
                let Some(count) = usize::try_from(day - s.calendar_start)
                    .ok()
                    .and_then(|ix| s.calendar.get(ix))
                    .copied()
                else {
                    row = row.child(div().flex_1().min_w_0());
                    continue;
                };
                let tip = format!(
                    "{}: {}",
                    long_date(day),
                    plural(count as usize, "commit", "commits")
                );
                let search = day_range_search(day, day);
                row = row.child(
                    div().flex_1().min_w_0().child(
                        div()
                            .id(("insights.day", usize::try_from(day).unwrap_or(0)))
                            .w_full()
                            .aspect_ratio(1.)
                            .rounded(px(1.5))
                            .bg(Self::heat(count, max, theme))
                            .cursor_pointer()
                            .tooltip(move |_, cx| text_tooltip(tip.clone().into(), cx))
                            .when(count > 0, |this| {
                                this.hover(|s| s.opacity(0.7)).on_click(cx.listener(
                                    move |this, _, _, cx| this.search(search.clone(), cx),
                                ))
                            }),
                    ),
                );
            }
            grid = grid.child(row);
        }
        let swatch = px(10.);
        let legend = div()
            .flex()
            .items_center()
            .gap(px(3.))
            .text_xs()
            .text_color(c.muted_foreground)
            .child("Less")
            .children([0, 1, 2, 3, 4].map(|step| {
                div()
                    .size(swatch)
                    .rounded(px(2.))
                    .bg(Self::heat(step, 4, theme))
            }))
            .child("More");
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(Self::section_title(
                "Activity",
                Some(format!(
                    "{} in the last year",
                    plural(total as usize, "commit", "commits")
                )),
                theme,
            ))
            .child(grid)
            .child(div().flex().justify_end().child(legend))
            .into_any_element()
    }

    fn render_bars(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let bars = &self.summary().bars;
        let max = bars.iter().map(|b| b.count).max().unwrap_or(0).max(1);
        let height = 120.;
        // Label every bar when they fit, otherwise every few.
        let every = bars.len().div_ceil(12).max(1);
        let mut row = div().flex().items_end().gap(px(2.)).h(px(height));
        let mut labels = div().flex().gap(px(2.));
        for (i, bar) in bars.iter().enumerate() {
            let tip = bar.tooltip.clone();
            let search = bar.search.clone();
            let share = bar.count as f32 / max as f32;
            row = row.child(
                div()
                    .id(("insights.bar", i))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .cursor_pointer()
                    .tooltip(move |_, cx| text_tooltip(tip.clone().into(), cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.search(search.clone(), cx)))
                    .child(
                        div()
                            .w_full()
                            .rounded_t(px(4.))
                            .bg(if bar.count == 0 { c.muted } else { c.success })
                            .h(px((share * height).max(2.)))
                            .hover(|s| s.opacity(0.8)),
                    ),
            );
            labels = labels.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .when(i % every == 0, |this| this.child(bar.label.clone())),
            );
        }
        let title = match self.period {
            Period::Month => "Commits per day",
            Period::All if bars.first().is_some_and(|b| b.label.len() == 4) => "Commits per year",
            Period::Year | Period::All => "Commits per month",
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(Self::section_title(
                title,
                Some(format!("busiest: {}", max_label(bars))),
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .pt(px(4.))
                    .border_b_1()
                    .border_color(c.border)
                    .child(row),
            )
            .child(labels)
            .into_any_element()
    }

    fn render_punch(&self, theme: &UiTheme) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let punch = &self.summary().punch;
        let max = punch.iter().flatten().copied().max().unwrap_or(0);
        let cell = px(14.);
        let gap = px(3.);
        let mut grid = div().flex().flex_col().gap(gap);
        for (weekday, hours) in punch.iter().enumerate() {
            let mut row = div().flex().items_center().gap(gap).child(
                div()
                    .w(px(30.))
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(WEEKDAYS[weekday]),
            );
            for (hour, count) in hours.iter().enumerate() {
                let tip = format!(
                    "{} {hour:02}:00–{:02}:00: {}",
                    WEEKDAYS[weekday],
                    (hour + 1) % 24,
                    plural(*count as usize, "commit", "commits")
                );
                row = row.child(
                    div()
                        .id(("insights.hour", weekday * 24 + hour))
                        .size(cell)
                        .rounded(px(3.))
                        .bg(Self::heat(*count, max, theme))
                        .tooltip(move |_, cx| text_tooltip(tip.clone().into(), cx)),
                );
            }
            grid = grid.child(row);
        }
        let mut hours = div().flex().gap(gap).pl(px(30.) + gap);
        for hour in 0..24 {
            hours = hours.child(
                div()
                    .w(cell)
                    .flex_none()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .when(hour % 6 == 0, |this| {
                        this.whitespace_nowrap().child(format!("{hour:02}"))
                    }),
            );
        }
        let (busy_day, busy_hour) = busiest_slot(punch);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(Self::section_title(
                "When commits happen",
                (max > 0)
                    .then(|| format!("most often {} around {busy_hour:02}:00", WEEKDAYS[busy_day])),
                theme,
            ))
            .child(grid.child(hours))
            .into_any_element()
    }

    /// The detail pane beside the list.
    pub fn render_detail(view: &Entity<Self>, cx: &mut App) -> gpui_kit::AnyElement {
        view.update(cx, |this, cx| {
            let theme = UiTheme::read(cx).clone();
            if let Some(placeholder) = this.placeholder(&theme) {
                return placeholder;
            }
            div()
                .id("insights.detail")
                .size_full()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(28.))
                        .p(px(20.))
                        .max_w(px(760.))
                        .child(this.render_calendar(&theme, cx))
                        .child(this.render_bars(&theme, cx))
                        .child(this.render_punch(&theme)),
                )
                .into_any_element()
        })
    }
}

fn max_label(bars: &[Bar]) -> String {
    bars.iter()
        .max_by_key(|b| b.count)
        .filter(|b| b.count > 0)
        .map_or_else(
            || "none".to_owned(),
            |b| b.tooltip.split(':').next().unwrap_or_default().to_owned(),
        )
}

fn busiest_slot(punch: &[[u32; 24]; 7]) -> (usize, usize) {
    let mut best = (0, 0, 0);
    for (day, hours) in punch.iter().enumerate() {
        for (hour, count) in hours.iter().enumerate() {
            if *count > best.2 {
                best = (day, hour, *count);
            }
        }
    }
    (best.0, best.1)
}

impl Render for InsightsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let branch = self.branch_name(cx);
        let toolbar = div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(44.))
            .px(px(12.))
            .border_b_1()
            .border_color(c.border)
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Insights"),
                    )
                    .when_some(branch, |this, branch| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(format!("on {branch}")),
                        )
                    }),
            )
            .child(
                ToggleGroup::new("insights.period")
                    .aria_label("Period")
                    .segmented(true)
                    .value([self.period.key()])
                    .item(ToggleGroupItem::new("insights.period.month", "month").child("30 Days"))
                    .item(ToggleGroupItem::new("insights.period.year", "year").child("Year"))
                    .item(ToggleGroupItem::new("insights.period.all", "all").child("All Time"))
                    .on_change({
                        let view = cx.entity().downgrade();
                        move |values, _, cx| {
                            if let Some(value) = values.first() {
                                let period = Period::from_key(value);
                                let _ = view.update(cx, |view, cx| view.set_period(period, cx));
                            }
                        }
                    }),
            );
        let body = match self.placeholder(&theme) {
            Some(placeholder) => placeholder,
            None => self.render_list(&theme, cx),
        };
        div().size_full().flex().flex_col().child(toolbar).child(
            div()
                .id("insights.list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body),
        )
    }
}

#[cfg(test)]
mod tests {
    use bonsai_git::{ChurnCommit, InsightsAuthor, InsightsCommit, days_from_civil};

    use super::*;

    fn sample() -> Insights {
        let today = days_from_civil(2026, 12, 1);
        let author = |name: &str| InsightsAuthor {
            name: name.to_owned(),
            email: format!("{name}@example.com"),
        };
        let commit = |day, author, hour| InsightsCommit {
            day,
            weekday: u8::try_from(weekday(day)).unwrap(),
            hour,
            author,
        };
        Insights {
            today,
            authors: vec![author("ada"), author("grace")],
            commits: vec![
                commit(today, 0, 9),
                commit(today - 1, 0, 9),
                commit(today - 40, 1, 14),
                commit(today - 400, 1, 22),
            ],
            paths: vec!["a.rs".into(), "b.rs".into()],
            churn: vec![
                ChurnCommit {
                    day: today,
                    paths: vec![0, 1],
                },
                ChurnCommit {
                    day: today - 1,
                    paths: vec![0],
                },
                ChurnCommit {
                    day: today - 40,
                    paths: vec![1],
                },
            ],
            churn_truncated: true,
        }
    }

    #[test]
    fn summarizes_each_period() {
        let insights = sample();
        // The view keeps one summary per period, found by `index`.
        for (i, period) in Period::ALL.into_iter().enumerate() {
            assert_eq!(period.index(), i);
        }
        let month = summarize(&insights, Period::Month);
        assert_eq!(month.commits, 2);
        assert_eq!(month.contributors, 1);
        assert_eq!(month.active_days, 2);
        assert_eq!(month.authors, [(0, 2)]);
        assert_eq!(month.files, [(0, 2), (1, 1)]);
        assert!(!month.files_partial);
        assert_eq!(month.bars.len(), 30);
        assert_eq!(month.bars.last().unwrap().count, 1);
        // 1 December 2026 is a Tuesday.
        assert_eq!(month.punch[1][9], 1);

        let year = summarize(&insights, Period::Year);
        assert_eq!(year.commits, 3);
        assert_eq!(year.authors, [(0, 2), (1, 1)]);
        assert_eq!(year.bars.len(), 12);
        assert_eq!(year.bars.last().unwrap().label, "Dec");
        assert_eq!(year.bars.iter().map(|b| b.count).sum::<u32>(), 3);

        let all = summarize(&insights, Period::All);
        assert_eq!(all.commits, 4);
        assert!(all.files_partial);
        assert_eq!(all.bars.iter().map(|b| b.count).sum::<u32>(), 4);
        // The calendar runs Monday-first for 53 weeks, ending today.
        assert_eq!(weekday(all.calendar_start), 0);
        assert_eq!(
            all.calendar.len() as i32,
            insights.today - all.calendar_start + 1
        );
        assert_eq!(all.calendar.iter().sum::<u32>(), 3);
    }

    #[test]
    fn searches_a_whole_day() {
        let day = days_from_civil(2026, 11, 30);
        assert_eq!(
            day_range_search(day, day),
            "since:\"2026-11-30 00:00\" until:\"2026-11-30 23:59:59\""
        );
        let search = crate::history::parse_search(&day_range_search(day, day));
        assert_eq!(search.filter.since.as_deref(), Some("2026-11-30 00:00"));
        assert_eq!(search.filter.until.as_deref(), Some("2026-11-30 23:59:59"));
    }

    #[test]
    fn groups_digits() {
        assert_eq!(group_digits(7), "7");
        assert_eq!(group_digits(100_000), "100,000");
        assert_eq!(group_digits(1_234_567), "1,234,567");
    }
}
