//! The app's own sheets: Software Update, What's New, About Bonsai and
//! Keyboard Shortcuts. They hold no state of their own; the workspace
//! shows one at a time and closes it with `close`.

use std::rc::Rc;

use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled, StyledImage as _, Window, div, img,
    prelude::FluentBuilder as _, px,
};

use crate::{
    commands::{COMMANDS, MenuPlacement},
    ui::{
        button::{Button, ButtonVariant},
        dialog::{dialog_footer, dialog_popup, dialog_title},
        kbd::Kbd,
        markdown::markdown,
        progress::Progress,
        theme::UiTheme,
    },
    updater::{self, Status, Updater},
};

/// Which app sheet is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppSheet {
    /// The update on offer, its notes and progress.
    Update,
    /// What changed in this version, after an update or from Help.
    WhatsNew {
        version: SharedString,
        notes: SharedString,
    },
    About,
    Shortcuts,
}

impl AppSheet {
    /// What's New for this build, since `since` when Bonsai just updated
    /// from it.
    #[must_use]
    pub fn whats_new(since: Option<&updater::Version>) -> Self {
        Self::WhatsNew {
            version: updater::Version::current().to_string().into(),
            notes: updater::whats_new(since).into(),
        }
    }
}

pub type Close = Rc<dyn Fn(&mut Window, &mut App)>;

/// The sheet's popup.
pub fn render(
    sheet: &AppSheet,
    updater: Option<&gpui_kit::Entity<Updater>>,
    close: Close,
    window: &mut Window,
    cx: &mut App,
) -> gpui_kit::AnyElement {
    match sheet {
        AppSheet::Update => match updater {
            Some(updater) => update(updater, close, cx),
            None => about(updater, close, window, cx),
        },
        AppSheet::WhatsNew { version, notes } => whats_new(version, notes, close, cx),
        AppSheet::About => about(updater, close, window, cx),
        AppSheet::Shortcuts => shortcuts(close, cx),
    }
}

/// A heading with an icon tile, a title and a line under it.
fn heading(
    icon: LucideIcon,
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    theme: &UiTheme,
) -> gpui_kit::Div {
    let c = &theme.colors;
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .flex_none()
                .size(px(40.))
                .rounded(px(10.))
                .bg(c.primary.opacity(0.12))
                .flex()
                .items_center()
                .justify_center()
                .child(lucide(icon).size(px(20.)).text_color(c.primary)),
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
                        .text_base()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(subtitle.into()),
                ),
        )
}

/// Release notes in a bordered box that scrolls on its own.
fn notes_box(
    id: &'static str,
    notes: &SharedString,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let c = &UiTheme::read(cx).colors;
    div()
        .id(id)
        .max_h(px(340.))
        .overflow_y_scroll()
        .rounded(px(8.))
        .border_1()
        .border_color(c.border)
        .bg(c.muted.opacity(0.3))
        .px(px(14.))
        .py(px(10.))
        .text_sm()
        .child(if notes.trim().is_empty() {
            div()
                .text_color(c.muted_foreground)
                .child("This release has no notes.")
                .into_any_element()
        } else {
            markdown((id, 0usize), notes.clone(), cx)
                .selectable(true)
                .into_any_element()
        })
}

fn close_button(
    id: &'static str,
    label: &'static str,
    variant: ButtonVariant,
    close: &Close,
) -> Button {
    let close = close.clone();
    Button::new(id)
        .label(label)
        .variant(variant)
        .on_click(move |_, window, cx| close(window, cx))
}

fn update(updater: &gpui_kit::Entity<Updater>, close: Close, cx: &mut App) -> gpui_kit::AnyElement {
    let theme = UiTheme::read(cx).clone();
    let c = &theme.colors;
    let state = updater.read(cx);
    let status = state.status().clone();
    let current = state.current().clone();
    let progress = state.progress();
    let blocker = state.in_place_blocker();
    let Some(offer) = state.offer().cloned() else {
        // Checked, and nothing newer: say so plainly.
        let (title, subtitle) = match &status {
            Status::Checking | Status::Idle => (
                "Checking for updates…".to_owned(),
                "Looking at Bonsai's releases on GitHub.".to_owned(),
            ),
            Status::Failed(error) => (
                "Bonsai couldn't check for updates".to_owned(),
                error.to_string(),
            ),
            _ => (
                "Bonsai is up to date".to_owned(),
                format!("Version {current} is the newest."),
            ),
        };
        return dialog_popup("update.popup", "Software Update", cx)
            .max_w(px(460.))
            .child(heading(
                if matches!(status, Status::Failed(_)) {
                    LucideIcon::CircleExclamationPoint
                } else {
                    LucideIcon::BadgeCheck
                },
                title,
                subtitle,
                &theme,
            ))
            .child(dialog_footer(cx).child(close_button(
                "update.done",
                "Done",
                ButtonVariant::Default,
                &close,
            )))
            .into_any_element();
    };
    let latest = offer.latest().clone();
    let date = latest
        .date
        .as_ref()
        .map(|d| format!(", released {d}"))
        .unwrap_or_default();
    let skipping = offer.releases.len();
    let subtitle = if skipping > 1 {
        format!("You have {current}. This brings {skipping} releases' worth of changes{date}.")
    } else {
        format!("You have {current}{date}.")
    };
    let notes = offer.notes.clone();

    let busy = matches!(status, Status::Downloading { .. } | Status::Verifying);
    let status_line: Option<(SharedString, Option<gpui_kit::Rgba>)> = match &status {
        Status::Downloading { received, total } => Some((
            format!(
                "Downloading… {} of {}",
                megabytes(*received),
                megabytes(*total)
            )
            .into(),
            None,
        )),
        Status::Verifying => Some((
            "Checking the download's checksum and signature…".into(),
            None,
        )),
        Status::Ready => Some((
            "Ready. Bonsai installs it when you relaunch or quit.".into(),
            None,
        )),
        Status::Failed(error) => Some((error.clone(), Some(c.destructive))),
        _ => blocker.clone().map(|b| (SharedString::from(b), None)),
    };

    let primary: Button = if blocker.is_some() {
        let page = latest.page.clone();
        let close = close.clone();
        Button::new("update.download")
            .label("Download…")
            .on_click(move |_, window, cx| {
                cx.open_url(if page.is_empty() {
                    updater::RELEASES_PAGE
                } else {
                    &page
                });
                close(window, cx);
            })
    } else {
        let updater = updater.downgrade();
        let label = match status {
            Status::Ready => "Relaunch Now",
            Status::Failed(_) => "Try Again",
            _ => "Install and Relaunch",
        };
        Button::new("update.install")
            .label(label)
            .disabled(busy)
            .on_click(move |_, _, cx| {
                let _ = updater.update(cx, |u, cx| u.install(true, cx));
            })
    };
    let skip = {
        let updater = updater.downgrade();
        let close = close.clone();
        Button::new("update.skip")
            .label("Skip This Version")
            .variant(ButtonVariant::Ghost)
            .disabled(busy || status == Status::Ready)
            .on_click(move |_, window, cx| {
                let _ = updater.update(cx, Updater::skip);
                close(window, cx);
            })
    };
    let later_label = if busy { "Hide" } else { "Later" };
    dialog_popup("update.popup", "Software Update", cx)
        .max_w(px(620.))
        .child(heading(
            LucideIcon::CircleArrowDown,
            format!("Bonsai {} is available", latest.version),
            subtitle,
            &theme,
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(c.muted_foreground)
                        .child("WHAT'S NEW"),
                )
                .child(notes_box("update.notes", &notes, cx)),
        )
        .when_some(progress.filter(|_| busy), |this, value| {
            this.child(
                Progress::new("update.progress")
                    .value(value * 100.)
                    .label("Download"),
            )
        })
        .when_some(status_line, |this, (line, color)| {
            this.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .text_color(color.unwrap_or(c.muted_foreground))
                    .child(
                        lucide(if color.is_some() {
                            LucideIcon::CircleExclamationPoint
                        } else {
                            LucideIcon::ShieldCheck
                        })
                        .size(px(12.))
                        .text_color(color.unwrap_or(c.muted_foreground)),
                    )
                    .child(line),
            )
        })
        .child(
            dialog_footer(cx)
                .child(div().flex_1().flex().child(skip))
                .child(close_button(
                    "update.later",
                    later_label,
                    ButtonVariant::Outline,
                    &close,
                ))
                .child(primary),
        )
        .into_any_element()
}

fn megabytes(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let mb = bytes as f64 / 1_000_000.;
    format!("{mb:.1} MB")
}

fn whats_new(
    version: &SharedString,
    notes: &SharedString,
    close: Close,
    cx: &mut App,
) -> gpui_kit::AnyElement {
    let theme = UiTheme::read(cx).clone();
    let all = Button::new("whats-new.all")
        .label("All Releases")
        .variant(ButtonVariant::Ghost)
        .on_click(|_, _, cx| cx.open_url(updater::RELEASES_PAGE));
    dialog_popup("whats-new.popup", "What's New in Bonsai", cx)
        .max_w(px(620.))
        .child(heading(
            LucideIcon::Sparkles,
            "What's New in Bonsai",
            format!("You're running Bonsai {version}."),
            &theme,
        ))
        .child(notes_box("whats-new.notes", notes, cx))
        .child(
            dialog_footer(cx)
                .child(div().flex_1().flex().child(all))
                .child(close_button(
                    "whats-new.done",
                    "Done",
                    ButtonVariant::Default,
                    &close,
                )),
        )
        .into_any_element()
}

fn about(
    updater: Option<&gpui_kit::Entity<Updater>>,
    close: Close,
    _window: &mut Window,
    cx: &mut App,
) -> gpui_kit::AnyElement {
    let theme = UiTheme::read(cx).clone();
    let c = &theme.colors;
    let version = updater::Version::current();
    let bundle = updater::install::running_bundle();
    let update_line: SharedString = match updater.map(|u| u.read(cx).status().clone()) {
        Some(Status::Checking) => "Checking for updates…".into(),
        Some(Status::UpToDate) => "Bonsai is up to date.".into(),
        Some(Status::Available | Status::Downloading { .. } | Status::Verifying) => updater
            .and_then(|u| {
                u.read(cx)
                    .offer()
                    .map(|o| format!("Bonsai {} is available.", o.version()))
            })
            .unwrap_or_default()
            .into(),
        Some(Status::Ready) => "An update is ready. It installs when you relaunch.".into(),
        Some(Status::Failed(error)) => error,
        _ => "".into(),
    };
    let muted = c.muted_foreground;
    let link = |id: &'static str, label: &'static str, icon: LucideIcon, url: &'static str| {
        Button::new(id)
            .variant(ButtonVariant::Ghost)
            .on_click(move |_, _, cx| cx.open_url(url))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(lucide(icon).size(px(14.)).text_color(muted))
                    .child(label),
            )
    };
    let check = updater.map(|updater| {
        let label = if updater.read(cx).has_update() {
            "Show Update…"
        } else {
            "Check for Updates"
        };
        Button::new("about.check")
            .label(label)
            .variant(ButtonVariant::Outline)
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(crate::commands::CheckForUpdates), cx);
            })
    });
    let mode = theme.mode;
    dialog_popup("about.popup", "About Bonsai", cx)
        .max_w(px(420.))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .pt(px(8.))
                .child(
                    img(crate::workspace::bonsai_mark(mode))
                        .size(px(72.))
                        .object_fit(gpui_kit::ObjectFit::Contain),
                )
                .child(
                    div()
                        .text_xl()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child("Bonsai"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(format!("Version {version}")),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child("A native Git client for macOS."),
                )
                .when(!update_line.is_empty(), |this| {
                    this.child(
                        div()
                            .pt(px(4.))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(update_line),
                    )
                })
                .children(check.map(|b| div().pt(px(6.)).child(b)))
                .when_some(bundle, |this, bundle| {
                    this.child(
                        div()
                            .pt(px(4.))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .max_w_full()
                            .truncate()
                            .child(bundle.display().to_string()),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_center()
                .gap(px(2.))
                .child(link(
                    "about.whats-new",
                    "Release Notes",
                    LucideIcon::Sparkles,
                    updater::RELEASES_PAGE,
                ))
                .child(link(
                    "about.source",
                    "Source",
                    LucideIcon::Code,
                    updater::REPOSITORY_PAGE,
                ))
                .child(link(
                    "about.issue",
                    "Report an Issue",
                    LucideIcon::Bug,
                    updater::NEW_ISSUE_PAGE,
                )),
        )
        .child(
            div()
                .text_center()
                .text_xs()
                .text_color(c.muted_foreground)
                .child("© 2026 Arya Jha. MIT License."),
        )
        .child(dialog_footer(cx).child(close_button(
            "about.done",
            "Done",
            ButtonVariant::Default,
            &close,
        )))
        .into_any_element()
}

/// The menu bar's commands that have keys, by menu.
#[must_use]
pub fn shortcut_groups() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
    let mut groups: Vec<(&'static str, Vec<(&'static str, &'static str)>)> = Vec::new();
    for command in COMMANDS {
        let Some(&keys) = command.keys.first() else {
            continue;
        };
        let group = match command.menu {
            Some(MenuPlacement::App) => "Bonsai",
            Some(MenuPlacement::File) => "File",
            Some(MenuPlacement::Edit) => "Edit",
            Some(MenuPlacement::View) => "View",
            Some(MenuPlacement::Repository) => "Repository",
            Some(MenuPlacement::Window) => "Window",
            Some(MenuPlacement::Help) => "Help",
            None => command.group,
        };
        let label = command.label.trim_end_matches('…');
        match groups.iter_mut().find(|(name, _)| *name == group) {
            Some((_, rows)) => rows.push((label, keys)),
            None => groups.push((group, vec![(label, keys)])),
        }
    }
    groups
}

fn shortcuts(close: Close, cx: &mut App) -> gpui_kit::AnyElement {
    let theme = UiTheme::read(cx).clone();
    let c = &theme.colors;
    let column = |groups: &[(&'static str, Vec<(&'static str, &'static str)>)]| {
        let mut col = div().flex_1().min_w_0().flex().flex_col().gap(px(14.));
        for (name, rows) in groups {
            let mut list = div().flex().flex_col().gap(px(2.));
            for (label, keys) in rows {
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .py(px(3.))
                        .child(div().text_sm().truncate().child(*label))
                        .child(Kbd::shortcut(*keys)),
                );
            }
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(c.muted_foreground)
                            .child(*name),
                    )
                    .child(list),
            );
        }
        col
    };
    let groups = shortcut_groups();
    // Two balanced columns, by row count.
    let total: usize = groups.iter().map(|(_, rows)| rows.len() + 2).sum();
    let mut split = groups.len();
    let mut running = 0;
    for (i, (_, rows)) in groups.iter().enumerate() {
        running += rows.len() + 2;
        if running * 2 >= total {
            split = i + 1;
            break;
        }
    }
    let (left, right) = groups.split_at(split);
    dialog_popup("shortcuts.popup", "Keyboard Shortcuts", cx)
        .max_w(px(720.))
        .child(dialog_title("shortcuts.title", cx).child("Keyboard Shortcuts"))
        .child(
            div()
                .id("shortcuts.list")
                .max_h(px(460.))
                .overflow_y_scroll()
                .flex()
                // Columns as tall as their shortcuts, not the list, so the
                // list scrolls to the last ones.
                .items_start()
                .gap(px(28.))
                .child(column(left))
                .child(column(right)),
        )
        .child(
            dialog_footer(cx)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child("Every command is in the Command Palette")
                        .child(Kbd::shortcut("secondary-k")),
                )
                .child(close_button(
                    "shortcuts.done",
                    "Done",
                    ButtonVariant::Default,
                    &close,
                )),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_list_every_bound_command_once() {
        let groups = shortcut_groups();
        let rows: usize = groups.iter().map(|(_, rows)| rows.len()).sum();
        let bound = COMMANDS.iter().filter(|c| !c.keys.is_empty()).count();
        assert_eq!(rows, bound);
        let names: Vec<_> = groups.iter().map(|(name, _)| *name).collect();
        assert_eq!(names[0], "Bonsai");
        assert!(names.contains(&"Help"));
    }
}
