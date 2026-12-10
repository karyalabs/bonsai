//! How an item and its parts are shown: times, counts, states with their
//! icons and colors, label colors, due dates and branch chips.

use std::time::{Duration, SystemTime};

use bonsai_providers::{ItemState, Label};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    App, InteractiveElement as _, IntoElement, ParentElement as _, Styled, div, px, rgb,
};

use crate::{activity_panel::ago, ui::theme::UiTheme};

use super::{HostedKind, Item};

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Reads an RFC 3339 time such as `2026-11-12T09:00:00Z` or
/// `2026-11-02T09:00:00.000000+00:00`.
#[must_use]
pub fn parse_time(text: &str) -> Option<SystemTime> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let days = days_from_civil(number(0..4)?, number(5..7)?, number(8..10)?);
    let mut seconds = days * 86_400 + number(11..13)? * 3_600 + number(14..16)? * 60;
    seconds += number(17..19)?;
    // The offset follows the seconds and any fraction.
    let rest = text
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign @ ('+' | '-')) = rest.chars().next() {
        let hours: i64 = rest.get(1..3)?.parse().ok()?;
        let minutes: i64 = rest.get(4..6)?.parse().ok()?;
        let offset = hours * 3_600 + minutes * 60;
        seconds -= if sign == '+' { offset } else { -offset };
    }
    let seconds = u64::try_from(seconds).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
}

pub(super) fn when(text: &str) -> String {
    parse_time(text).map_or_else(|| text.get(..10).unwrap_or(text).to_owned(), ago)
}

pub(super) fn comment_count(n: u32) -> String {
    if n == 1 {
        "1 comment".to_owned()
    } else {
        format!("{n} comments")
    }
}

/// An item's state in words: "Not Planned" for an issue closed that way.
pub(super) fn item_state_label(item: &Item) -> &'static str {
    if item.not_planned && item.state == ItemState::Closed {
        "Not Planned"
    } else {
        state_label(item.state)
    }
}

pub(super) fn item_icon(kind: HostedKind, item: &Item) -> LucideIcon {
    if item.not_planned && item.state == ItemState::Closed {
        LucideIcon::CircleSlash
    } else {
        state_icon(kind, item.state)
    }
}

pub(super) fn item_color(item: &Item, cx: &App) -> gpui_kit::Hsla {
    if item.not_planned && item.state == ItemState::Closed {
        UiTheme::read(cx).colors.muted_foreground.into()
    } else {
        state_color(item.state, cx)
    }
}

fn state_label(state: ItemState) -> &'static str {
    match state {
        ItemState::Open => "Open",
        ItemState::Draft => "Draft",
        ItemState::Merged => "Merged",
        ItemState::Closed => "Closed",
    }
}

/// How a pull request's state reads, such as "Merged".
#[must_use]
pub fn pull_state_label(state: ItemState) -> &'static str {
    state_label(state)
}

/// The icon Pull Requests marks a pull request in `state` with.
#[must_use]
pub fn pull_state_icon(state: ItemState) -> LucideIcon {
    state_icon(HostedKind::PullRequests, state)
}

/// The color Pull Requests marks a pull request in `state` with.
#[must_use]
pub fn pull_state_color(state: ItemState, cx: &App) -> gpui_kit::Hsla {
    state_color(state, cx)
}

pub(super) fn state_icon(kind: HostedKind, state: ItemState) -> LucideIcon {
    match (kind, state) {
        (HostedKind::Issues, ItemState::Closed) => LucideIcon::CircleCheck,
        (HostedKind::Issues, _) => LucideIcon::CircleDot,
        (_, ItemState::Open) => LucideIcon::GitPullRequest,
        (_, ItemState::Draft) => LucideIcon::GitPullRequestDraft,
        (_, ItemState::Merged) => LucideIcon::GitMerge,
        (_, ItemState::Closed) => LucideIcon::GitPullRequestClosed,
    }
}

/// A color for a new label, picked from its name so the same name always
/// gets the same one.
pub(super) fn label_color_for(name: &str) -> &'static str {
    const COLORS: [&str; 10] = [
        "d73a4a", "e99695", "f9d0c4", "fbca04", "0e8a16", "c2e0c6", "1d76db", "bfdadc", "5319e7",
        "d4c5f9",
    ];
    let sum = name.bytes().fold(0usize, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(usize::from(byte))
    });
    COLORS[sum % COLORS.len()]
}

pub(crate) fn label_color(label: &Label) -> Option<gpui_kit::Rgba> {
    let hex = label.color.as_deref()?.trim_start_matches('#');
    (hex.len() == 6)
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
        .map(rgb)
}

/// How a milestone's due date reads: "Due Dec 10, 2026".
#[must_use]
pub fn due_text(due_on: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut parts = due_on.splitn(3, '-').map(str::parse::<usize>);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(year)), Some(Ok(month @ 1..=12)), Some(Ok(day))) => {
            format!("Due {} {day}, {year}", MONTHS[month - 1])
        }
        _ => format!("Due {due_on}"),
    }
}

pub(super) fn state_color(state: ItemState, cx: &App) -> gpui_kit::Hsla {
    let c = &UiTheme::read(cx).colors;
    match state {
        ItemState::Open => c.success,
        ItemState::Draft => c.muted_foreground,
        ItemState::Merged => c.info,
        ItemState::Closed => c.destructive,
    }
    .into()
}

pub(super) fn branch_chip(name: String, cx: &App) -> impl IntoElement {
    let c = &UiTheme::read(cx).colors;
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(c.muted)
        .text_color(c.foreground)
        .child(name)
}

/// A line inside an item's detail saying that what is beside it couldn't
/// be read again, and why: it shows as it was last read.
pub(crate) fn stale_note(
    id: &'static str,
    text: String,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let theme = UiTheme::read(cx);
    let c = &theme.colors;
    div()
        .id(id)
        .debug_selector(|| id.into())
        .flex()
        .items_start()
        .gap(px(6.))
        .text_xs()
        .text_color(c.muted_foreground)
        .child(
            div().pt(px(1.)).child(
                lucide(LucideIcon::TriangleExclamationPoint)
                    .size(px(12.))
                    .text_color(c.warning),
            ),
        )
        .child(div().min_w_0().child(text))
}

/// The line over a list that couldn't be read again, saying so and why:
/// what's below it is as it was last read.
pub(crate) fn not_updated(
    id: &'static str,
    why: &str,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let c = &UiTheme::read(cx).colors;
    div()
        .id(id)
        .debug_selector(|| id.into())
        .flex()
        .items_start()
        .gap(px(6.))
        .px(px(12.))
        .py(px(6.))
        .border_b_1()
        .border_color(c.border)
        .text_xs()
        .text_color(c.muted_foreground)
        .child(
            div().pt(px(1.)).child(
                lucide(LucideIcon::TriangleExclamationPoint)
                    .size(px(12.))
                    .text_color(c.warning),
            ),
        )
        .child(div().min_w_0().child(format!("Not updated. {why}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rfc3339_times() {
        let at = |s| {
            parse_time(s)
                .unwrap()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs()
        };
        assert_eq!(at("1970-01-01T00:00:00Z"), 0);
        assert_eq!(at("2026-11-12T09:00:00Z"), 1_794_474_000);
        assert_eq!(at("2026-11-02T09:00:00.000000+00:00"), 1_793_610_000);
        assert_eq!(at("2026-11-12T10:30:00+01:30"), 1_794_474_000);
        assert_eq!(parse_time("yesterday"), None);
    }

    #[test]
    fn reads_due_dates() {
        assert_eq!(due_text("2026-12-10"), "Due Dec 10, 2026");
        assert_eq!(due_text("2027-01-05"), "Due Jan 5, 2027");
        assert_eq!(due_text("soon"), "Due soon");
    }
}
