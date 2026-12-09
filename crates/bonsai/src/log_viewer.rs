//! A CI job's whole log in the CI Runs view: a list that draws only the
//! lines on screen, with Find (⌘F), jumping between errors, foldable groups,
//! and Copy Log and Save Log….

use std::{path::PathBuf, sync::Arc};

use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, HighlightStyle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, ListHorizontalSizingBehavior,
    ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled, StyledText, Subscription, Task, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, px, uniform_list,
};

use crate::{
    job_log::{JobLog, LineKind, Match, SHOWN_BYTES, match_from, matches_in},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
        tooltip::text_tooltip,
    },
};

/// Each line's height.
const ROW: f32 = 18.;

pub struct LogViewer {
    log: Arc<JobLog>,
    /// The file name Save Log… offers.
    file_name: String,
    /// Whether each group is open.
    open: Vec<bool>,
    /// The lines shown, with folded groups' lines left out.
    rows: Arc<Vec<u32>>,
    /// The row of the longest shown line, which sets the list's width.
    widest: usize,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    find: Option<Find>,
    /// The line Find or an error jump last went to.
    target: Option<u32>,
    /// The error run last jumped to, in [`JobLog::errors`].
    error_at: Option<usize>,
    /// What Copy Log or Save Log… last did.
    notice: Option<(bool, SharedString)>,
    task: Option<Task<()>>,
}

struct Find {
    input: Entity<InputState>,
    _subscription: Subscription,
    query: String,
    matches: Arc<Vec<Match>>,
    /// The match shown, in `matches`.
    current: Option<usize>,
    /// The search running in the background, if the query just changed.
    task: Option<Task<()>>,
}

impl LogViewer {
    /// Shows `log`, at its first error, or at its end if it has none.
    pub fn new(log: Arc<JobLog>, file_name: String, cx: &mut Context<Self>) -> Self {
        let open = log.initial_open();
        let (rows, widest) = log.visible_rows(&open);
        let mut this = Self {
            log,
            file_name,
            open,
            rows: Arc::new(rows),
            widest,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            find: None,
            target: None,
            error_at: None,
            notice: None,
            task: None,
        };
        if this.log.errors().is_empty() {
            this.scroll
                .scroll_to_item(this.rows.len().saturating_sub(1), ScrollStrategy::Bottom);
        } else {
            this.go_to_error(true, cx);
        }
        this
    }

    #[must_use]
    pub fn log(&self) -> &Arc<JobLog> {
        &self.log
    }

    /// The lines shown, by their index in the log.
    #[must_use]
    pub fn rows(&self) -> &[u32] {
        &self.rows
    }

    /// The line Find or an error jump last went to.
    #[must_use]
    pub fn target(&self) -> Option<u32> {
        self.target
    }

    /// The error run last jumped to, counted from 0, and how many there are.
    #[must_use]
    pub fn error_position(&self) -> (Option<usize>, usize) {
        (self.error_at, self.log.errors().len())
    }

    /// The match shown, counted from 0, and how many there are, while Find
    /// is open.
    #[must_use]
    pub fn match_position(&self) -> Option<(Option<usize>, usize)> {
        let find = self.find.as_ref()?;
        Some((find.current, find.matches.len()))
    }

    #[must_use]
    pub fn is_open(&self, group: usize) -> bool {
        self.open.get(group).copied().unwrap_or(true)
    }

    /// Folds or unfolds a group.
    pub fn toggle_group(&mut self, group: usize, cx: &mut Context<Self>) {
        if let Some(open) = self.open.get_mut(group) {
            *open = !*open;
            self.rebuild_rows();
            cx.notify();
        }
    }

    /// Opens or folds every group.
    pub fn set_all_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.open.iter_mut().for_each(|o| *o = open);
        self.rebuild_rows();
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        let (rows, widest) = self.log.visible_rows(&self.open);
        self.rows = Arc::new(rows);
        self.widest = widest;
    }

    /// Shows a line: opens the groups it's in and scrolls to it.
    fn reveal(&mut self, line: u32) {
        let closed: Vec<usize> = self
            .log
            .enclosing(line as usize)
            .filter(|group| !self.open[*group])
            .collect();
        if !closed.is_empty() {
            for group in closed {
                self.open[group] = true;
            }
            self.rebuild_rows();
        }
        self.target = Some(line);
        if let Ok(row) = self.rows.binary_search(&line) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    /// The log line at the top of the list.
    fn top_line(&self) -> u32 {
        let row = {
            let state = self.scroll.0.borrow();
            state.deferred_scroll_to_item.as_ref().map_or_else(
                || state.base_handle.logical_scroll_top().0,
                |d| d.item_index,
            )
        };
        self.rows.get(row).copied().unwrap_or(0)
    }

    /// Jumps to the next error run, or the one before, wrapping round.
    pub fn go_to_error(&mut self, forward: bool, cx: &mut Context<Self>) {
        let errors = self.log.errors();
        if errors.is_empty() {
            return;
        }
        let at = match self.error_at {
            Some(at) if forward => (at + 1) % errors.len(),
            Some(at) => at.checked_sub(1).unwrap_or(errors.len() - 1),
            None => {
                // From where the list is, the first time.
                let here = self.target.unwrap_or_else(|| self.top_line());
                if forward {
                    errors.partition_point(|&line| line < here) % errors.len()
                } else {
                    errors
                        .partition_point(|&line| line < here)
                        .checked_sub(1)
                        .unwrap_or(errors.len() - 1)
                }
            }
        };
        self.error_at = Some(at);
        let line = errors[at];
        self.reveal(line);
        cx.notify();
    }

    /// Opens Find, or selects its text if it's open.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = if let Some(find) = &self.find {
            find.input.clone()
        } else {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in log"));
            let subscription = cx.subscribe_in(
                &input,
                window,
                |this, input, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        let query = input.read(cx).value().to_string();
                        this.search(query, cx);
                    }
                    InputEvent::PressEnter { shift, .. } => this.go_to_match(!shift, cx),
                    _ => {}
                },
            );
            self.find = Some(Find {
                input: input.clone(),
                _subscription: subscription,
                query: String::new(),
                matches: Arc::default(),
                current: None,
                task: None,
            });
            input
        };
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    /// Closes Find and its highlights.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Searches the log for `query` in the background; the first match at
    /// or after the top of the list is shown once it's done.
    pub fn search(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        if find.query == query {
            return;
        }
        find.query.clone_from(&query);
        if query.is_empty() {
            find.matches = Arc::default();
            find.current = None;
            find.task = None;
            cx.notify();
            return;
        }
        let log = self.log.clone();
        let search = cx
            .background_executor()
            .spawn(async move { log.find(&query) });
        find.task = Some(cx.spawn(async move |this, cx| {
            let matches = search.await;
            let _ = this.update(cx, |this, cx| {
                let from = this.target.unwrap_or_else(|| this.top_line());
                let Some(find) = &mut this.find else {
                    return;
                };
                find.task = None;
                find.current = match_from(&matches, from);
                find.matches = Arc::new(matches);
                if let Some(at) = find.current {
                    let line = find.matches[at].line;
                    this.reveal(line);
                }
                cx.notify();
            });
        }));
    }

    /// Shows the next match, or the one before, wrapping round.
    pub fn go_to_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        let count = find.matches.len();
        if count == 0 {
            return;
        }
        let at = match find.current {
            Some(at) if forward => (at + 1) % count,
            Some(at) => at.checked_sub(1).unwrap_or(count - 1),
            None => 0,
        };
        find.current = Some(at);
        let line = find.matches[at].line;
        self.reveal(line);
        cx.notify();
    }

    /// Copies the whole log.
    pub fn copy(&mut self, cx: &mut Context<Self>) {
        let log = self.log.clone();
        let text = cx
            .background_executor()
            .spawn(async move { log.full_text() });
        self.task = Some(cx.spawn(async move |this, cx| {
            let text = text.await;
            let _ = this.update(cx, |this, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                this.notice = Some((true, "Copied.".into()));
                this.task = None;
                cx.notify();
            });
        }));
    }

    /// Asks where to save the log, then saves it.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let directory = crate::runs_view::downloads_dir();
        let path = cx.prompt_for_new_path(&directory, Some(&self.file_name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.save_to(path, cx));
        })
        .detach();
    }

    /// Saves the whole log to `path`.
    pub fn save_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let log = self.log.clone();
        let target = path.clone();
        let write = cx
            .background_executor()
            .spawn(async move { std::fs::write(&target, log.full_text()) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |this, cx| {
                this.task = None;
                this.notice = Some(match result {
                    Ok(()) => (
                        true,
                        format!(
                            "Saved as {}.",
                            path.file_name().map_or_default(|n| n.to_string_lossy())
                        )
                        .into(),
                    ),
                    Err(error) => (false, format!("Couldn't save the log: {error}").into()),
                });
                cx.notify();
            });
        }));
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        let secondary = keys.modifiers.secondary(cx);
        let shift = keys.modifiers.shift;
        match keys.key.as_str() {
            "f" if secondary && !shift => self.open_find(window, cx),
            "g" if secondary => self.go_to_match(!shift, cx),
            "f8" => self.go_to_error(!shift, cx),
            "escape" if self.find.is_some() => self.close_find(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_lines(&self, theme: &UiTheme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let log = self.log.clone();
        let rows = self.rows.clone();
        let open = self.open.clone();
        let (matches, current) = self.find.as_ref().map_or((Arc::default(), None), |find| {
            (find.matches.clone(), find.current)
        });
        let target = self.target;
        let entity = cx.entity();
        let c = &theme.colors;
        let mono = theme.fonts.mono.clone();
        let muted = c.muted_foreground;
        let error = c.destructive;
        let warning = c.warning;
        let foreground = c.foreground;
        let target_bg = c.warning.opacity(0.12);
        let match_bg: Hsla = c.warning.opacity(0.35).into();
        let current_bg: Hsla = c.warning.into();
        let first = log.dropped();
        let digits = (first + log.len()).to_string().len();
        let gutter = 7. * f32::from(u16::try_from(digits).unwrap_or(12)) + 16.;
        uniform_list("runs.log.lines", rows.len(), move |range, _, _| {
            range
                .map(|row| {
                    let line = rows[row];
                    let index = line as usize;
                    let full = log.line(index);
                    let mut shown = full.len().min(SHOWN_BYTES);
                    while !full.is_char_boundary(shown) {
                        shown -= 1;
                    }
                    let text = &full[..shown];
                    let kind = log.kind(index);
                    let mut highlights = Vec::new();
                    for at in matches_in(&matches, line) {
                        let m = matches[at];
                        if m.end as usize > shown {
                            break;
                        }
                        highlights.push((
                            m.start as usize..m.end as usize,
                            HighlightStyle {
                                background_color: Some(if current == Some(at) {
                                    current_bg
                                } else {
                                    match_bg
                                }),
                                ..HighlightStyle::default()
                            },
                        ));
                    }
                    let label: SharedString = if text.is_empty() {
                        " ".into()
                    } else if shown < full.len() {
                        format!("{text}…").into()
                    } else {
                        text.to_owned().into()
                    };
                    let group = log.group_at(index);
                    div()
                        .id(("runs.log.line", row))
                        .h(px(ROW))
                        .flex()
                        .items_center()
                        .whitespace_nowrap()
                        .when(target == Some(line), |this| this.bg(target_bg))
                        .child(
                            div()
                                .w(px(gutter))
                                .flex_none()
                                .pr(px(10.))
                                .flex()
                                .justify_end()
                                .text_color(muted)
                                .child((first + index + 1).to_string()),
                        )
                        .child(div().flex_none().w(px(
                            12. * f32::from(u8::try_from(log.depth(index)).unwrap_or(u8::MAX))
                        )))
                        .when_some(group, |this, group| {
                            let is_open = open[group];
                            let entity = entity.clone();
                            this.cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, |this, cx| this.toggle_group(group, cx));
                                })
                                .child(
                                    lucide(if is_open {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(px(12.))
                                    .mr(px(4.))
                                    .text_color(muted),
                                )
                        })
                        .child(
                            div()
                                .flex_none()
                                .pr(px(12.))
                                .text_color(match kind {
                                    LineKind::Error => error,
                                    LineKind::Warning => warning,
                                    LineKind::Group | LineKind::Plain => foreground,
                                })
                                .when(kind == LineKind::Group, |this| {
                                    this.font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                })
                                .child(StyledText::new(label).with_highlights(highlights)),
                        )
                })
                .collect()
        })
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(Some(self.widest))
        .track_scroll(&self.scroll)
        .size_full()
        .py(px(4.))
        .font_family(mono)
        .text_xs()
    }
}

/// A small icon button with a tooltip.
fn tool(id: &'static str, icon: LucideIcon, tip: &'static str, theme: &UiTheme) -> Button {
    let color = theme.colors.foreground;
    Button::new(id)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::IconSm)
        .aria_label(tip)
        .style_with(move |button| button.tooltip(move |_, cx| text_tooltip(tip.into(), cx)))
        .child(lucide(icon).size(px(14.)).text_color(color))
}

/// "1,234" for 1234.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Render for LogViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let entity = cx.entity();
        let (error_at, errors) = self.error_position();
        let groups = !self.log.groups().is_empty();
        let any_open = self.open.iter().any(|open| *open);
        let mut toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .py(px(4.))
            .border_b_1()
            .border_color(c.border)
            .text_xs();
        if let Some(find) = &self.find {
            let count = if find.task.is_some() {
                "Searching…".to_owned()
            } else if find.query.is_empty() {
                String::new()
            } else if find.matches.is_empty() {
                "No matches".to_owned()
            } else {
                let more = if find.matches.len() == crate::job_log::MAX_MATCHES {
                    "+"
                } else {
                    ""
                };
                format!(
                    "{} of {}{more}",
                    find.current.map_or(0, |at| at + 1),
                    thousands(find.matches.len())
                )
            };
            let none = find.matches.is_empty();
            toolbar = toolbar
                .child(
                    div()
                        .w(px(220.))
                        .child(Input::new(&find.input).aria_label("Find in log")),
                )
                .child(
                    div()
                        .min_w(px(72.))
                        .text_color(c.muted_foreground)
                        .child(count),
                )
                .child({
                    let entity = entity.clone();
                    tool(
                        "runs.log.find.previous",
                        LucideIcon::ChevronUp,
                        "Previous Match (⇧⌘G)",
                        &theme,
                    )
                    .disabled(none)
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.go_to_match(false, cx));
                    })
                })
                .child({
                    let entity = entity.clone();
                    tool(
                        "runs.log.find.next",
                        LucideIcon::ChevronDown,
                        "Next Match (⌘G)",
                        &theme,
                    )
                    .disabled(none)
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.go_to_match(true, cx));
                    })
                })
                .child({
                    let entity = entity.clone();
                    tool(
                        "runs.log.find.close",
                        LucideIcon::X,
                        "Close Find (Esc)",
                        &theme,
                    )
                    .on_click(move |_, window, cx| {
                        entity.update(cx, |this, cx| this.close_find(window, cx));
                    })
                });
        } else {
            let entity = entity.clone();
            toolbar = toolbar.child(
                tool(
                    "runs.log.find",
                    LucideIcon::Search,
                    "Find in Log (⌘F)",
                    &theme,
                )
                .on_click(move |_, window, cx| {
                    entity.update(cx, |this, cx| this.open_find(window, cx));
                }),
            );
        }
        toolbar = toolbar.child(div().flex_1());
        if errors > 0 {
            toolbar = toolbar
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_color(c.destructive)
                        .child(
                            lucide(LucideIcon::CircleX)
                                .size(px(13.))
                                .text_color(c.destructive),
                        )
                        .child(match error_at {
                            Some(at) => format!("Error {} of {}", at + 1, thousands(errors)),
                            None if errors == 1 => "1 error".to_owned(),
                            None => format!("{} errors", thousands(errors)),
                        }),
                )
                .child({
                    let entity = entity.clone();
                    tool(
                        "runs.log.error.previous",
                        LucideIcon::ArrowUp,
                        "Previous Error (⇧F8)",
                        &theme,
                    )
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.go_to_error(false, cx));
                    })
                })
                .child({
                    let entity = entity.clone();
                    tool(
                        "runs.log.error.next",
                        LucideIcon::ArrowDown,
                        "Next Error (F8)",
                        &theme,
                    )
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.go_to_error(true, cx));
                    })
                });
        }
        if groups {
            let entity = entity.clone();
            toolbar = toolbar.child(
                tool(
                    "runs.log.fold",
                    if any_open {
                        LucideIcon::ChevronsDownUp
                    } else {
                        LucideIcon::ChevronsUpDown
                    },
                    if any_open {
                        "Fold All Groups"
                    } else {
                        "Unfold All Groups"
                    },
                    &theme,
                )
                .on_click(move |_, _, cx| {
                    entity.update(cx, |this, cx| this.set_all_open(!any_open, cx));
                }),
            );
        }
        toolbar = toolbar
            .child({
                let entity = entity.clone();
                tool("runs.log.copy", LucideIcon::Copy, "Copy Log", &theme)
                    .disabled(self.task.is_some())
                    .on_click(move |_, _, cx| {
                        entity.update(cx, LogViewer::copy);
                    })
            })
            .child({
                let entity = entity.clone();
                tool("runs.log.save", LucideIcon::Download, "Save Log…", &theme)
                    .disabled(self.task.is_some())
                    .on_click(move |_, _, cx| {
                        entity.update(cx, LogViewer::save);
                    })
            });
        let dropped = self.log.dropped();
        let mut notes: Vec<(bool, SharedString)> = Vec::new();
        if dropped > 0 {
            notes.push((
                true,
                format!(
                    "Showing the last {} of {} lines. Open in Browser for the rest.",
                    thousands(self.log.len()),
                    thousands(dropped + self.log.len())
                )
                .into(),
            ));
        }
        notes.extend(self.notice.clone());
        div()
            .id("runs.log")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !this.focus.contains_focused(window, cx) {
                        window.focus(&this.focus, cx);
                    }
                }),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(c.muted.opacity(0.35))
            .child(toolbar)
            .children(notes.into_iter().map(|(ok, text)| {
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .border_b_1()
                    .border_color(c.border)
                    .text_xs()
                    .text_color(if ok {
                        c.muted_foreground
                    } else {
                        c.destructive
                    })
                    .child(text)
            }))
            .child(if self.log.is_empty() {
                div()
                    .p(px(12.))
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child("The log is empty.")
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_lines(&theme, cx))
                    .into_any_element()
            })
    }
}

impl gpui_kit::Focusable for LogViewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
