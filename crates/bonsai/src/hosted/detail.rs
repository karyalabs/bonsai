//! The detail pane of the selected pull request or issue: its header,
//! actions and sections.

use std::{fmt::Write as _, rc::Rc};

use bonsai_providers::{CheckState, ItemState, Verdict};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, Entity, ExternalPaths, Focusable as _, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled, Window, div, list, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    button::{Button, ButtonSize, ButtonVariant, style_button},
    composer::Composer,
    menu::Menu,
    tag::Tag,
    textarea::Textarea,
    theme::UiTheme,
    toggle_group::{ToggleGroup, ToggleGroupItem},
};

use super::{
    CheckTarget, Checks, Commits, Conversation, EntryAt, Files, HostedKind, HostedView,
    check_color, check_icon, checks_summary,
    display::{branch_chip, comment_count, item_color, item_icon, item_state_label, when},
    label_color,
    merge::{MERGE_METHODS, behind_note, conflict_note},
    merge_blockers, merge_options,
    rows::{Row, focused_of},
    timeline_order_with,
};

/// The space around the detail pane's content.
const PANE_PADDING: f32 = 20.;

/// A row of the detail pane, which is one list so that it scrolls as one
/// and draws only the rows on screen: a conversation of hundreds of
/// comments or a diff of thousands of lines costs a frame what its
/// visible rows cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DetailRow {
    /// The title, description and actions, down to the section switch.
    Top,
    /// That the conversation is loading, failed or empty.
    ConversationStatus,
    /// That the comments below couldn't be read again, and why.
    ConversationStale,
    /// That the threads on the diff's lines, listed below, couldn't be
    /// read again, and why.
    ThreadsStale,
    /// The comment at this index of the conversation.
    Comment(usize),
    /// The event at this index of the item's events.
    Event(usize),
    /// The thread on the diff's lines at this index of the pull
    /// request's threads: where it is and how it starts.
    Thread(usize),
    /// The box a new comment is written in.
    Reply,
    Commits,
    /// The review bar and how many files are viewed, or that the files
    /// are loading, failed or none.
    FilesHead,
    /// A part of the changed file at this index: its header and first
    /// lines, then each next [`FILE_CHUNK`] lines of its diff.
    File(usize, usize),
    /// The threads on files the pull request no longer changes, under
    /// its files.
    OrphanThreads,
}

impl DetailRow {
    /// The space between this row, at `index`, and the one above.
    fn gap_above(self, index: usize) -> f32 {
        match self {
            Self::Top => PANE_PADDING,
            // Comments, events and files sit closer to each other than
            // to what's above them.
            Self::Comment(_) | Self::Event(_) | Self::Thread(_) | Self::File(_, 0) if index > 1 => {
                10.
            }
            // A file's parts join up.
            Self::File(..) if index > 1 => 0.,
            _ => 14.,
        }
    }
}

/// Which part of the detail pane [`HostedView::render_part`] builds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Top,
    Reply,
}

/// What a pull request's detail shows below its description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailSection {
    Conversation,
    Commits,
    Files,
}

impl DetailSection {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Commits => "commits",
            Self::Files => "files",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "commits" => Self::Commits,
            "files" => Self::Files,
            _ => Self::Conversation,
        }
    }
}

impl HostedView {
    #[must_use]
    pub fn showing_files(&self) -> bool {
        self.section == DetailSection::Files
    }

    #[must_use]
    pub fn section(&self) -> DetailSection {
        self.section
    }

    /// Shows the selected pull request's changed files, or its conversation.
    pub fn show_files(&mut self, show: bool, cx: &mut Context<Self>) {
        self.show_section(
            if show {
                DetailSection::Files
            } else {
                DetailSection::Conversation
            },
            cx,
        );
    }

    /// Shows the selected pull request's conversation, commits or files.
    pub fn show_section(&mut self, section: DetailSection, cx: &mut Context<Self>) {
        // A thread asked for in Files isn't jumped to once Files is
        // left: before, the jump waited, and took the pane there
        // whenever Files next drew.
        if section != DetailSection::Files {
            self.drop_thread_jump();
        }
        self.section = section;
        self.load_files(cx);
        self.load_commits(cx);
        cx.notify();
    }

    /// The selected item's detail pane: its description and actions, then
    /// its conversation, commits or files. Only the rows on screen are
    /// built and laid out: see [`DetailRow`].
    pub fn render_detail(view: &Entity<Self>, window: &Window, cx: &mut App) -> AnyElement {
        let this = view.read(cx);
        let Some(item) = this.selected() else {
            let theme = UiTheme::read(cx);
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.colors.muted_foreground)
                .child(match this.kind {
                    HostedKind::PullRequests => "Select a pull request",
                    HostedKind::Issues => "Select an issue",
                })
                .into_any_element();
        };
        let number = item.number;
        let section = if item.pull.is_some() {
            this.section
        } else {
            DetailSection::Conversation
        };
        let rows = this.detail_rows(number, section, window, cx);
        let covered = this.action_error(number).is_some();
        let state = this
            .detail_list
            .show_covered((number, section), &rows, covered);
        // A thread asked for from the conversation, the merge box or
        // Previous and Next is scrolled to once its row is listed.
        if section == DetailSection::Files {
            this.age_thread_settle();
            if let Some((at, offset)) = this.take_thread_jump(number, &rows) {
                this.detail_list.scroll_to(at, offset);
            }
        }
        let rows: Rc<Vec<DetailRow>> = Rc::new(rows.into_iter().map(|row| row.row).collect());
        let last = rows.len().saturating_sub(1);
        let row_view = view.clone();
        let body = list(state, move |ix, _, cx| {
            let Some(&row) = rows.get(ix) else {
                return div().into_any_element();
            };
            let element = Self::render_detail_row(&row_view, number, row, cx);
            if row == DetailRow::Reply && element.is_none() {
                return div()
                    .h(px(if ix == last { PANE_PADDING } else { 0. }))
                    .into_any_element();
            }
            div()
                .w_full()
                .px(px(PANE_PADDING))
                .pt(px(row.gap_above(ix)))
                .when(ix == last, |this| this.pb(px(PANE_PADDING)))
                .children(element)
                .into_any_element()
        })
        .size_full();
        // Why the last thing done to the item failed, over the rows, so
        // it shows wherever the pane is scrolled to: the reply box is a
        // conversation away from the merge box, and a thread deep in the
        // files further still.
        let failed = this.action_error(number).map(|error| {
            let c = &UiTheme::read(cx).colors;
            let dismiss = view.clone();
            div()
                .debug_selector(|| "hosted.action-error".into())
                .flex()
                .items_start()
                .gap(px(8.))
                .px(px(PANE_PADDING))
                .py(px(6.))
                .border_b_1()
                .border_color(c.border)
                .bg(gpui_kit::Hsla::from(c.destructive).opacity(0.08))
                .text_xs()
                .child(
                    div().pt(px(1.)).child(
                        lucide(LucideIcon::CircleX)
                            .size(px(13.))
                            .text_color(c.destructive),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_color(c.foreground)
                        .child(error.to_owned()),
                )
                .child(
                    div()
                        .debug_selector(|| "hosted.action-error.dismiss".into())
                        .child(
                            Button::new("hosted.action-error.dismiss")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::IconSm)
                                .aria_label("Dismiss")
                                .child(
                                    lucide(LucideIcon::X)
                                        .size(px(13.))
                                        .text_color(c.muted_foreground),
                                )
                                .on_click(move |_, _, cx| {
                                    dismiss.update(cx, Self::dismiss_action_error);
                                }),
                        ),
                )
        });
        let pane = div()
            .id("hosted.detail")
            .size_full()
            .flex()
            .flex_col()
            .children(failed)
            .child(
                div()
                    .debug_selector(|| "hosted.detail.rows".into())
                    .flex_1()
                    .min_h_0()
                    .child(body),
            );
        if section != DetailSection::Files {
            return pane.into_any_element();
        }
        let release = view.clone();
        let release_out = view.clone();
        pane.on_mouse_up(MouseButton::Left, move |_, _, cx| {
            release.update(cx, |this, cx| {
                if this.picking_lines {
                    this.picking_lines = false;
                    cx.notify();
                }
            });
        })
        // A drag let go of outside the pane ends the picking too, or
        // the comment box would stay hidden.
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
            release_out.update(cx, |this, cx| {
                if this.picking_lines {
                    this.picking_lines = false;
                    cx.notify();
                }
            });
        })
        // Where the menu a right click on diff lines opens is drawn.
        .child(
            div()
                .absolute()
                .size_0()
                .child(Menu::new(&this.line_menu, "Line actions").context_area(div())),
        )
        .into_any_element()
    }

    /// The first row of the detail pane on screen, counted from 0, and
    /// how many rows it was last drawn with: the top, then a row for each
    /// comment and event and the reply box, or for each
    /// [`FILE_CHUNK`](super::lines::FILE_CHUNK) lines of each file.
    #[must_use]
    pub fn detail_scroll(&self) -> (usize, usize) {
        (self.detail_list.top(), self.detail_list.len())
    }

    /// How far the first row of the detail pane on screen is scrolled
    /// past the pane's top.
    #[cfg(test)]
    pub(crate) fn detail_offset(&self) -> f32 {
        self.detail_list.top_offset()
    }

    /// Whether row `at` of the detail pane was wholly on screen when
    /// last drawn.
    #[cfg(test)]
    pub(crate) fn detail_row_shows(&self, at: usize) -> bool {
        self.detail_list.shows(at)
    }

    /// What the height of each row of the detail pane follows from, for
    /// the selected item's section that shows: a row whose number
    /// changes is measured again.
    #[cfg(test)]
    pub(crate) fn detail_row_stamps(&self, window: &Window, cx: &App) -> Vec<u64> {
        let Some(number) = self.selected else {
            return Vec::new();
        };
        self.detail_rows(number, self.section, window, cx)
            .iter()
            .map(Row::stamp)
            .collect()
    }

    /// Scrolls the detail pane to `offset` into its row `row`.
    #[cfg(test)]
    pub(crate) fn scroll_detail_to(&self, row: usize, offset: f32) {
        self.detail_list.scroll_to(row, offset);
    }

    /// Whether row `at` of the detail pane is kept built, even out of
    /// view, for the input `focus` while it has the keyboard.
    #[cfg(test)]
    pub(crate) fn detail_row_holds(&self, at: usize, focus: &gpui_kit::FocusHandle) -> bool {
        self.detail_list.holds_focus(at, focus)
    }

    /// The rows of the detail pane for item `number` showing `section`,
    /// top to bottom. Each says which thing it is (a comment by the
    /// host's id, not its place), so the pane stays where it is as rows
    /// come and go above it; what its height follows from, so one that
    /// changed off screen is measured again; and the input it holds, so
    /// typing reaches a box that's scrolled out of view.
    fn detail_rows(
        &self,
        number: u64,
        section: DetailSection,
        window: &Window,
        cx: &App,
    ) -> Vec<Row<DetailRow>> {
        // The top's height follows from most of what's read, as do the
        // few rows that stand alone, so they're measured again whenever
        // they're near the screen.
        let mut top = Vec::new();
        if let Some(editing) = self.editing.as_ref().filter(|e| e.number == number) {
            top.extend([
                editing.title.focus_handle(cx),
                editing.body.focus_handle(cx),
                editing.new_label.focus_handle(cx),
            ]);
        }
        if let Some(message) = self.merge_message.as_ref().filter(|m| m.number == number) {
            top.extend([
                message.title.focus_handle(cx),
                message.body.focus_handle(cx),
            ]);
        }
        if let Some(dismissing) = self.dismissing.as_ref().filter(|d| d.number == number) {
            top.push(dismissing.message.focus_handle(cx));
        }
        let mut rows = vec![
            Row::new(DetailRow::Top, "top")
                .restless()
                .focusable(focused_of(top, window)),
        ];
        match section {
            DetailSection::Conversation => {
                // The threads on the diff's lines are part of what was
                // said: each is listed where it started.
                let index = self.thread_index(number);
                let threads = &index.summaries;
                // That they are as last read, when reading them again
                // failed: before, only Files said so.
                let threads_stale = || {
                    self.threads_stale(number)
                        .map(|_| Row::new(DetailRow::ThreadsStale, "threads stale").restless())
                };
                match self.conversation(number) {
                    Some(Conversation::Loaded(comments))
                        if !(comments.is_empty()
                            && self.events(number).is_empty()
                            && threads.is_empty()) =>
                    {
                        if self.conversation_stale(number).is_some() {
                            rows.push(
                                Row::new(DetailRow::ConversationStale, "conversation stale")
                                    .restless(),
                            );
                        }
                        rows.extend(threads_stale());
                        let events = self.events(number);
                        let edited = self.comment_edit.as_ref().filter(|(n, ..)| *n == number);
                        let confirming = self.confirming_delete_comment();
                        let started: Vec<&str> =
                            threads.iter().map(|t| t.created_at.as_str()).collect();
                        let order = timeline_order_with(comments, events, &started);
                        rows.extend(order.into_iter().map(|at| {
                            match at {
                                EntryAt::Thread(i) => {
                                    let thread = &threads[i];
                                    Row::new(DetailRow::Thread(i), ("thread", &thread.thread))
                                        .stamped((
                                            thread.replies,
                                            thread.resolved,
                                            thread.first.len(),
                                        ))
                                }
                                EntryAt::Comment(i) => {
                                    let comment = &comments[i];
                                    let editor = edited
                                        .filter(|(_, id, _)| *id == comment.id)
                                        .map(|(.., editor)| editor.focus_handle(cx));
                                    let row = if comment.id.is_empty() {
                                        Row::new(DetailRow::Comment(i), ("comment at", i))
                                    } else {
                                        Row::new(DetailRow::Comment(i), ("comment", &comment.id))
                                    };
                                    // A body of another length wraps
                                    // to other lines; one of the same
                                    // length all but never does, and
                                    // reading every body on every
                                    // frame would cost more than a
                                    // rare stale height.
                                    row.stamped((
                                        comment.body.len(),
                                        comment.reactions.len(),
                                        editor.is_some(),
                                        confirming == Some(comment.id.as_str()),
                                    ))
                                    .focusable(editor)
                                }
                                EntryAt::Event(i) => {
                                    let event = &events[i];
                                    Row::new(
                                        DetailRow::Event(i),
                                        (
                                            "event",
                                            &event.created_at,
                                            &event.actor,
                                            std::mem::discriminant(&event.kind),
                                        ),
                                    )
                                }
                            }
                        }));
                    }
                    other => {
                        if matches!(other, Some(Conversation::Loaded(_))) {
                            rows.extend(threads_stale());
                        }
                        rows.push(Row::new(DetailRow::ConversationStatus, "status").restless());
                    }
                }
                rows.push(
                    Row::new(DetailRow::Reply, "reply")
                        .restless()
                        .focusable(self.composer.as_ref().map(|c| c.focus_handle(cx))),
                );
            }
            DetailSection::Commits => rows.push(Row::new(DetailRow::Commits, "commits").restless()),
            DetailSection::Files => {
                rows.push(
                    Row::new(DetailRow::FilesHead, "files")
                        .restless()
                        .focusable(self.review_summary.as_ref().map(|s| s.focus_handle(cx))),
                );
                rows.extend(self.file_rows(number, window, cx));
                rows.extend(self.orphan_row(number, window, cx));
            }
        }
        rows
    }

    /// One row of the detail pane, or nothing for a reply box that isn't
    /// there.
    fn render_detail_row(
        view: &Entity<Self>,
        number: u64,
        row: DetailRow,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let this = view.read(cx);
        // What's selected can't change between a render and its layout,
        // but a row for another item would be wrong, so nothing is drawn.
        if this.selected_number() != Some(number) {
            return None;
        }
        let status = |text: SharedString, failed: bool, cx: &App| {
            let c = &UiTheme::read(cx).colors;
            div()
                .text_sm()
                .text_color(if failed {
                    c.destructive
                } else {
                    c.muted_foreground
                })
                .child(text)
                .into_any_element()
        };
        Some(match row {
            DetailRow::Top => Self::render_part(view, Part::Top, cx)?,
            DetailRow::Reply => Self::render_part(view, Part::Reply, cx)?,
            DetailRow::ConversationStatus => match this.conversation(number) {
                None | Some(Conversation::Loading) => status("Loading comments…".into(), false, cx),
                Some(Conversation::Failed(error)) => status(error.clone(), true, cx),
                Some(Conversation::Loaded(_)) => status("No comments yet.".into(), false, cx),
            },
            DetailRow::ConversationStale => super::stale_note(
                "hosted.conversation.stale",
                format!("Not updated. {}", this.conversation_stale(number)?),
                cx,
            )
            .into_any_element(),
            DetailRow::ThreadsStale => super::stale_note(
                "hosted.conversation.threads-stale",
                format!("Threads not updated. {}", this.threads_stale(number)?),
                cx,
            )
            .into_any_element(),
            DetailRow::Comment(i) => {
                let Some(Conversation::Loaded(comments)) = this.conversation(number) else {
                    return None;
                };
                Self::render_comment(view, this, number, i, comments.get(i)?, cx)
            }
            DetailRow::Event(i) => Self::render_event(this.events(number).get(i)?, cx),
            DetailRow::Thread(i) => Self::render_thread_row(view, number, i, cx)?,
            DetailRow::OrphanThreads => Self::render_orphans(view, number, cx)?,
            DetailRow::Commits => Self::render_commits(view, number, cx),
            DetailRow::FilesHead => Self::render_files_head(view, number, cx),
            DetailRow::File(i, part) => Self::render_file(view, number, i, part, cx)?,
        })
    }

    /// The top of the detail pane (the selected item's title, description
    /// and actions, down to the section switch) or the reply box under
    /// its conversation, which read the same state.
    fn render_part(view: &Entity<Self>, part: Part, cx: &mut App) -> Option<AnyElement> {
        let this = view.read(cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let item = this.selected().cloned()?;
        let kind = this.kind;
        let can_check_out = this.can_check_out(&item);
        let leftover = this.leftover_branch(&item, cx);
        let delete_branch = view.clone();
        let reviewers_row = Self::render_reviewers(view, this, &item, cx);
        let assignees_row = Self::render_assignees(this, &item, cx);
        let milestone_row = Self::render_milestone(this, &item, cx);
        let closes_row = Self::render_closes(view, this, &item, cx);
        let color = item_color(&item, cx);
        let web = item.web_url.clone();
        // An Azure DevOps work item's type and state lead the line, as
        // words rather than chips: only tags are chips.
        let kinds: String = item.kinds.iter().fold(String::new(), |mut line, kind| {
            let _ = write!(line, "{kind} · ");
            line
        });
        let mut meta = format!(
            "{kinds}{} opened {} · updated {}",
            item.author.name(),
            when(&item.created_at),
            when(&item.updated_at)
        );
        if let Some(comments) = item.comments {
            let _ = write!(meta, " · {}", comment_count(comments));
        }
        let mut labels = div().flex().flex_wrap().gap(px(6.));
        for (i, label) in item.labels.iter().enumerate() {
            let mut tag = Tag::new(("hosted.label", i), label.name.clone());
            if let Some(color) = label_color(label) {
                tag = tag.dot(color);
            }
            labels = labels.child(tag);
        }
        let body = if item.body.trim().is_empty() {
            div()
                .text_sm()
                .italic()
                .text_color(c.muted_foreground)
                .child("No description.")
                .into_any_element()
        } else {
            Self::rich_text(
                view,
                SharedString::from(format!("hosted.body.{}", item.number)),
                &item.body,
                cx,
            )
        };
        let editor = this
            .editing
            .as_ref()
            .filter(|e| e.number == item.number)
            .map(|editing| Self::render_editor(view, this, editing, &item, cx));
        let editing = editor.is_some();
        let edit = view.clone();
        let check_out = view.clone();
        let in_worktree = view.clone();
        let start_branch = view.clone();
        let toggle = view.clone();
        let can_change_state = this.can_change_state(&item);
        let changing_state = this.changing_state == Some(item.number);
        let noun = match kind {
            HostedKind::PullRequests => "Pull Request",
            HostedKind::Issues => "Issue",
        };
        let can_close_not_planned = this.can_close_not_planned(&item);
        let not_planned = view.clone();
        let toggle_label = match (item.state.is_open(), changing_state) {
            (true, false) => format!("Close {noun}"),
            (true, true) => "Closing…".to_owned(),
            (false, false) => format!("Reopen {noun}"),
            (false, true) => "Reopening…".to_owned(),
        };
        let posting = this.posting == Some(item.number);
        let reviewable = item.pull.is_some() && item.state.is_open();
        let reviewing = this.reviewing == Some(item.number);
        let can_request_changes = this.can_request_changes();
        let reviewed = this.reviewed(item.number);
        let pending = this.current_drafts(item.number).len();
        let can_attach = this.can_attach();
        let attaching = this.attaching(item.number);
        let reply = this
            .composer
            .clone()
            .filter(|_| part == Part::Reply)
            .map(|composer| {
            let empty = composer.read(cx).value().trim().is_empty() || attaching > 0;
            let attach = view.clone();
            let send = view.clone();
            let approve = view.clone();
            let request = view.clone();
            let style = theme.clone();
            let buttons = div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(
                    Menu::new(&this.replies_menu, "Saved replies")
                        .trigger_style_with(move |button| {
                            style_button(
                                button,
                                false,
                                ButtonVariant::Ghost,
                                ButtonSize::IconSm,
                                &style,
                            )
                        })
                        .trigger(
                            lucide(LucideIcon::MessageSquareText)
                                .size(px(14.))
                                .text_color(c.muted_foreground),
                        ),
                )
                .when(can_attach, |this| {
                    this.child(crate::attach::button(
                        "hosted.attach",
                        attaching,
                        move |_, window, cx| {
                            attach.update(cx, |this, cx| this.pick_attachments(window, cx));
                        },
                        cx,
                    ))
                })
                .child(div().flex_1())
                .when(reviewable, |this| {
                    this.when(can_request_changes, |this| {
                        this.child(
                            Button::new("hosted.request-changes")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .label("Request Changes")
                                .disabled(empty || reviewing)
                                .on_click(move |_, window, cx| {
                                    request.update(cx, |this, cx| {
                                        this.review(Verdict::RequestChanges, window, cx);
                                    });
                                }),
                        )
                    })
                    .child(
                        Button::new("hosted.approve")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Check)
                                    .size(px(14.))
                                    .text_color(c.success),
                            )
                            .label(if reviewing { "Sending…" } else { "Approve" })
                            .disabled(reviewing || attaching > 0)
                            .on_click(move |_, window, cx| {
                                approve.update(cx, |this, cx| {
                                    this.review(Verdict::Approve, window, cx);
                                });
                            }),
                    )
                })
                .child(
                    Button::new("hosted.comment")
                        .size(ButtonSize::Sm)
                        .label(if posting { "Commenting…" } else { "Comment" })
                        .disabled(empty || posting)
                        .on_click(move |_, window, cx| {
                            send.update(cx, |this, cx| this.comment(window, cx));
                        }),
                );
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .when_some(reviewed, |this, verdict| {
                    let (icon, color, text) = match verdict {
                        Verdict::Approve => (
                            LucideIcon::CircleCheck,
                            c.success,
                            "You approved this pull request.",
                        ),
                        Verdict::RequestChanges => {
                            (LucideIcon::CircleExclamationPoint, c.warning, "You asked for changes.")
                        }
                    };
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_xs()
                            .child(lucide(icon).size(px(14.)).text_color(color))
                            .child(text),
                    )
                })
                .when(reviewable && pending > 0, |this| {
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::MessageSquareMore)
                                    .size(px(14.))
                                    .text_color(c.warning),
                            )
                            .child(if pending == 1 {
                                "Your 1 pending line comment is sent with Approve or Request Changes."
                                    .to_owned()
                            } else {
                                format!(
                                    "Your {pending} pending line comments are sent with Approve or Request Changes."
                                )
                            }),
                    )
                })
                .when_some(this.comment_box.clone(), |this, comment_box| {
                    let composer = div()
                        .id("hosted.comment-box")
                        .child(Composer::new(&comment_box).min_h(px(76.)));
                    // Files dropped on it are attached.
                    this.child(if can_attach {
                        let drop = view.clone();
                        composer.on_drop(move |paths: &ExternalPaths, window, cx| {
                            let paths = paths.paths().to_vec();
                            drop.update(cx, |this, cx| this.attach_files(paths, window, cx));
                        })
                    } else {
                        composer
                    })
                })
                .when(this.comment_box.is_none(), |this| {
                    this.child(Textarea::new(&composer).aria_label("New comment"))
                })
                .child(buttons)
        });
        if part == Part::Reply {
            return reply.map(IntoElement::into_any_element);
        }
        let can_rerun = this.can_rerun_checks();
        let rerun_label = this.rerun_checks_label();
        let this_rerunning = this.rerunning == Some(item.number);
        let rerun_icon = c.foreground;
        let checks_box = match this.checks(item.number) {
            Some(Checks::Loaded(checks)) if !checks.is_empty() => {
                let (state, summary) = checks_summary(checks);
                let mut list = div()
                    .flex()
                    .flex_col()
                    .p(px(10.))
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(
                                lucide(check_icon(state))
                                    .size(px(16.))
                                    .text_color(check_color(state, cx)),
                            )
                            .child(div().flex_1().child(summary))
                            .when(state == CheckState::Failure && can_rerun, |this| {
                                let rerunning = this_rerunning;
                                this.child(
                                    Button::new("hosted.checks.rerun")
                                        .child(
                                            lucide(LucideIcon::RotateCcw)
                                                .size(px(13.))
                                                .text_color(rerun_icon),
                                        )
                                        .label(if rerunning {
                                            "Starting…"
                                        } else {
                                            rerun_label
                                        })
                                        .size(ButtonSize::Sm)
                                        .variant(ButtonVariant::Outline)
                                        .disabled(rerunning)
                                        .on_click({
                                            let view = view.clone();
                                            move |_, _, cx| {
                                                view.update(cx, Self::rerun_failed_checks);
                                            }
                                        }),
                                )
                            }),
                    )
                    // The checks below are as they were last read.
                    .when_some(this.checks_stale(item.number), |list, why| {
                        list.child(
                            div()
                                .id("hosted.checks.stale")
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
                                .child(div().min_w_0().child(format!("Not updated. {why}"))),
                        )
                    });
                for (i, check) in checks.iter().enumerate() {
                    // A check of the host's own CI opens its run here,
                    // with its log; another service's opens its page,
                    // and says so with the mark of a link that leaves.
                    let target = this.check_target(check);
                    let opens = target != CheckTarget::Nothing;
                    let external = matches!(target, CheckTarget::Browser(_));
                    let tip = if external {
                        "Open in Browser"
                    } else {
                        "Open in CI Runs"
                    };
                    list = list.child(
                        div()
                            .id(("hosted.check", i))
                            .debug_selector(|| format!("hosted.check.{i}"))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .pl(px(24.))
                            .pr(px(4.))
                            .h(px(22.))
                            .rounded(px(4.))
                            .text_xs()
                            .when(opens, |row| {
                                let view = view.clone();
                                row.cursor_pointer()
                                    .hover(|row| row.bg(c.muted))
                                    .tooltip(move |_, cx| {
                                        crate::ui::tooltip::text_tooltip(tip.into(), cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |this, cx| this.open_check(i, cx));
                                    })
                            })
                            .child(
                                lucide(check_icon(check.state))
                                    .size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(check_color(check.state, cx)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(check.name.clone()),
                            )
                            .when(external, |row| {
                                row.child(
                                    div()
                                        .debug_selector(|| format!("hosted.check.{i}.external"))
                                        .flex_shrink_0()
                                        .child(
                                            lucide(LucideIcon::ExternalLink)
                                                .size(px(11.))
                                                .text_color(c.muted_foreground),
                                        ),
                                )
                            }),
                    );
                }
                Some(list.into_any_element())
            }
            Some(Checks::Failed(error)) => Some(
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(format!("Couldn't load checks: {error}"))
                    .into_any_element(),
            ),
            _ => None,
        };
        let can_set_draft = item.pull.is_some() && this.can_set_draft();
        let drafting = this.drafting == Some(item.number);
        let draft_row = (can_set_draft && item.state == ItemState::Draft).then(|| {
            let ready = view.clone();
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .p(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(c.border)
                .child(
                    lucide(LucideIcon::GitPullRequestDraft)
                        .size(px(16.))
                        .text_color(c.muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .child("This pull request is still a draft."),
                )
                .child(
                    Button::new("hosted.ready")
                        .size(ButtonSize::Sm)
                        .label(if drafting {
                            "Marking…"
                        } else {
                            "Ready for Review"
                        })
                        .disabled(drafting)
                        .on_click(move |_, _, cx| {
                            ready.update(cx, |this, cx| this.set_draft(false, cx));
                        }),
                )
        });
        let to_draft = view.clone();
        let mergeable = item.pull.is_some() && item.state == ItemState::Open;
        let base_menu = (mergeable && this.session().is_ok()).then(|| this.base_menu.clone());
        let setting_base = this.setting_base();
        let merging = this.merging == Some(item.number);
        let merge_method = this.merge_method;
        let base = item.pull.as_ref().map_or("", |p| p.base.as_str());
        let preview = this.merge_preview();
        let conflicts = preview.map_or(&[][..], |p| p.conflicts.as_slice());
        let behind = preview.map_or(0, |p| p.behind);
        let auto_merge = item.pull.as_ref().is_some_and(|p| p.auto_merge);
        let checks_pending = matches!(
            this.checks(item.number),
            Some(Checks::Loaded(checks))
                if !checks.is_empty() && checks_summary(checks).0 != CheckState::Success
        );
        let can_auto_merge = this.can_auto_merge();
        let setting_auto_merge = this.setting_auto_merge == Some(item.number);
        let (merge_note, merge_color): (SharedString, _) = if auto_merge {
            ("Merges on its own once its checks pass".into(), c.success)
        } else if conflicts.is_empty() {
            match this.checks(item.number) {
                Some(Checks::Loaded(checks)) if !checks.is_empty() => {
                    match checks_summary(checks).0 {
                        CheckState::Failure => ("Some checks failed".into(), c.destructive),
                        CheckState::Pending => ("Checks are still running".into(), c.warning),
                        _ => ("Ready to merge".into(), c.success),
                    }
                }
                _ => ("Ready to merge".into(), c.success),
            }
        } else {
            (conflict_note(conflicts, base).into(), c.destructive)
        };
        // The host's own reasons it won't merge yet, when it gives them.
        let readiness = this.merge_readiness(item.number).cloned();
        let (merge_note, merge_color) = match readiness.as_ref().and_then(merge_blockers::summary) {
            Some(note) if !auto_merge => (note.into(), c.warning),
            _ => (merge_note, merge_color),
        };
        let host_says_behind = readiness
            .as_ref()
            .is_some_and(|r| r.blockers.contains(&bonsai_providers::MergeBlocker::Behind));
        let fork_push_note = this.fork_push_note(&item);
        let queue_label = readiness
            .as_ref()
            .and_then(|r| merge_blockers::queue_label(r, merging));
        // In the queue, that is what there is to say of it, and the queue
        // merges it when its turn comes.
        let queue_note = readiness.as_ref().and_then(merge_blockers::queue_note);
        let queued = queue_note.is_some();
        // A queue that is about to drop it isn't good news.
        let queue_failing = readiness.as_ref().is_some_and(super::queue::failing);
        let can_leave_queue = readiness
            .as_ref()
            .and_then(|r| r.merge_queue.as_ref())
            .is_none_or(super::queue::can_leave);
        let (merge_note, merge_color) = match queue_note {
            Some(note) if queue_failing => (note.into(), c.warning),
            Some(note) => (note.into(), c.success),
            None => (merge_note, merge_color),
        };
        // Until the host has said how the base branch takes merges, a
        // plain merge may be one it refuses: the button waits, and says so.
        let waiting = mergeable && this.merge_waits_for_host(&item);
        let waiting_label = this.waiting_merge_label(&item);
        let (merge_note, merge_color) = if waiting && !auto_merge {
            ("Checking whether it can merge…".into(), c.warning)
        } else {
            (merge_note, merge_color)
        };
        // A merge train takes "merge when checks pass" as boarding once
        // they have, which Add to Merge Train asks for itself.
        let train = readiness
            .as_ref()
            .and_then(|r| r.merge_queue.as_ref())
            .is_some_and(|q| q.train);
        let blocked_count = readiness.as_ref().map_or(0, merge_blockers::blocking_count);
        let blocked_tip = merge_blockers::blocked_tip(blocked_count);
        let blocked = readiness.as_ref().is_some_and(merge_blockers::blocks_merge);
        let admin_label = readiness.as_ref().and_then(merge_blockers::admin_label);
        let offers_auto_merge =
            merge_blockers::offers_auto_merge(readiness.as_ref(), checks_pending);
        let is_queue = queue_label.is_some();
        let blockers_box = merge_blockers::render(view, &item, cx);
        // A merge queue takes neither a commit message nor a branch to
        // delete: it merges as the repository says.
        let merge_options =
            (mergeable && !is_queue).then(|| merge_options::render(view, &item, cx));
        let merged_here = merge_options::render_merged_here(view, &item, cx);
        let updating_branch = this.updating_branch == Some(item.number);
        let can_update_branch = this.can_update_branch();
        let behind_row =
            (item.state == ItemState::Open && behind > 0 && !host_says_behind).then(|| {
                let on_update = view.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border)
                    .child(
                        lucide(LucideIcon::GitBranch)
                            .size(px(16.))
                            .text_color(c.warning),
                    )
                    .child(div().flex_1().text_sm().child(behind_note(behind, base)))
                    .when(can_update_branch, |this| {
                        this.child(
                            Button::new("hosted.update-branch")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .label(if updating_branch {
                                    "Updating…"
                                } else {
                                    "Update Branch"
                                })
                                .disabled(updating_branch)
                                .on_click(move |_, _, cx| {
                                    on_update.update(cx, Self::update_branch);
                                }),
                        )
                    })
            });
        let merge_row = mergeable.then(|| {
            let selected = MERGE_METHODS
                .iter()
                .position(|(m, _, _)| *m == merge_method)
                .map(|i| SharedString::from(i.to_string()));
            let mut group = ToggleGroup::new("hosted.merge-method")
                .aria_label("How to merge")
                .segmented(true)
                .value(selected);
            for (i, (_, short, _)) in MERGE_METHODS.iter().enumerate() {
                group = group.item(
                    ToggleGroupItem::new(
                        SharedString::from(format!("hosted.merge-method.{i}")),
                        i.to_string(),
                    )
                    .aria_label(*short)
                    .child(div().text_xs().child(*short)),
                );
            }
            let on_method = view.clone();
            let group = group.on_change(move |next, window, cx| {
                if let Some((method, _, _)) = next
                    .first()
                    .and_then(|i| i.parse::<usize>().ok())
                    .and_then(|i| MERGE_METHODS.get(i))
                {
                    on_method.update(cx, |this, cx| {
                        this.set_merge_method(*method, cx);
                        this.refill_merge_message(window, cx);
                    });
                }
            });
            let label = admin_label.unwrap_or_else(|| {
                MERGE_METHODS
                    .iter()
                    .find(|(m, _, _)| *m == merge_method)
                    .map_or("Merge Pull Request", |(_, _, label)| label)
            });
            let on_merge = view.clone();
            // Merging can't work while the box above lists anything to do,
            // unless the host lets this viewer past it, so the button says
            // so instead of inviting a click that fails.
            let merge_button = match queue_label {
                Some(queue_label) => Button::new("hosted.enqueue")
                    .size(ButtonSize::Sm)
                    .label(queue_label)
                    .when(queued, |b| b.variant(ButtonVariant::Outline))
                    .disabled(merging || (queued && !can_leave_queue)),
                None => Button::new("hosted.merge")
                    .size(ButtonSize::Sm)
                    .label(if merging {
                        "Merging…"
                    } else if waiting {
                        waiting_label.unwrap_or(label)
                    } else {
                        label
                    })
                    .disabled(merging),
            };
            let merge_button = if waiting {
                let theme = theme.clone();
                let label = waiting_label.unwrap_or(label);
                merge_button
                    .aria_label(format!(
                        "{label}, unavailable: {}",
                        super::queue::WAITING_TIP
                    ))
                    .style_with(move |button| {
                        crate::ui::inactive_primary(button, ButtonSize::Sm, &theme)
                    })
                    .into_any_element()
            } else if queued {
                // Leaving the queue is open whatever holds a merge back.
                merge_button
                    .on_click(move |_, _, cx| on_merge.update(cx, Self::dequeue))
                    .into_any_element()
            } else if blocked {
                let theme = theme.clone();
                merge_button
                    .aria_label(format!("{label}, unavailable: {blocked_tip}"))
                    .style_with(move |button| {
                        crate::ui::inactive_primary(button, ButtonSize::Sm, &theme)
                    })
                    .into_any_element()
            } else if is_queue {
                merge_button
                    .on_click(move |_, _, cx| on_merge.update(cx, Self::enqueue))
                    .into_any_element()
            } else {
                merge_button
                    .on_click(move |_, _, cx| on_merge.update(cx, Self::merge))
                    .into_any_element()
            };
            let merge_button = div().id("hosted.merge.tip").child(merge_button).when(
                waiting || (blocked && !queued),
                |this| {
                    let tip = SharedString::from(if waiting {
                        super::queue::WAITING_TIP.to_owned()
                    } else {
                        blocked_tip.clone()
                    });
                    this.tooltip(move |_, cx| crate::ui::tooltip::text_tooltip(tip.clone(), cx))
                },
            );
            // Checks or reviews still to come: the host can merge it once
            // they do. While merging itself can't, this is the box's primary.
            let auto_button = (can_auto_merge
                && if auto_merge {
                    !(queued && train)
                } else {
                    offers_auto_merge && !queued && !train
                })
            .then(|| {
                let on_auto = view.clone();
                Button::new("hosted.auto-merge")
                    .when(!blocked || auto_merge, |b| {
                        b.variant(ButtonVariant::Outline)
                    })
                    .size(ButtonSize::Sm)
                    .label(match (setting_auto_merge, auto_merge) {
                        (true, _) => "Saving…",
                        (false, true) => "Cancel Auto-Merge",
                        (false, false) => "Merge When Checks Pass",
                    })
                    .disabled(setting_auto_merge)
                    .on_click(move |_, _, cx| {
                        on_auto.update(cx, |this, cx| this.set_auto_merge(!auto_merge, cx));
                    })
            });
            // One layout for every pull request: what's going on at the
            // left, the actions at the right, and under it when it's narrow.
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .p(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(c.border)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            lucide(LucideIcon::GitMerge)
                                .flex_none()
                                .size(px(16.))
                                .text_color(merge_color),
                        )
                        // Wraps beside the actions rather than running
                        // under them, such as a queue's note with its
                        // estimate.
                        .child(
                            div()
                                .id("hosted.merge-note")
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .child(merge_note)
                                .when(!conflicts.is_empty(), |this| {
                                    let list = SharedString::from(conflicts.join("\n"));
                                    this.tooltip(move |_, cx| {
                                        crate::ui::tooltip::text_tooltip(list.clone(), cx)
                                    })
                                }),
                        ),
                )
                .child(
                    div()
                        .ml_auto()
                        .max_w_full()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .items_center()
                        .gap(px(8.))
                        .children(auto_button)
                        // A merge queue merges the way its branch says to.
                        .when(!is_queue, |row| row.child(group))
                        .child(merge_button),
                )
                .children(merge_options)
        });
        let section = if item.pull.is_some() {
            this.section
        } else {
            DetailSection::Conversation
        };
        let section_switch = if item.pull.is_some() {
            let count = match this.files(item.number) {
                Some(Files::Loaded(files)) => format!("Files ({})", files.len()),
                _ => "Files".to_owned(),
            };
            let commit_count = match this.commits(item.number) {
                Some(Commits::Loaded(commits)) => format!("Commits ({})", commits.len()),
                _ => "Commits".to_owned(),
            };
            let on_switch = view.clone();
            div()
                .pt(px(6.))
                .flex()
                .child(
                    ToggleGroup::new("hosted.section")
                        .aria_label("Show")
                        .segmented(true)
                        .value(Some(SharedString::from(section.key())))
                        .item(
                            ToggleGroupItem::new("hosted.section.conversation", "conversation")
                                .aria_label("Conversation")
                                .child(div().text_xs().child("Conversation")),
                        )
                        .item(
                            ToggleGroupItem::new("hosted.section.commits", "commits")
                                .aria_label("Commits")
                                .child(div().text_xs().child(commit_count)),
                        )
                        .item(
                            ToggleGroupItem::new("hosted.section.files", "files")
                                .aria_label("Files")
                                .child(div().text_xs().child(count)),
                        )
                        .on_change(move |next, _, cx| {
                            let section = next.first().map_or(DetailSection::Conversation, |v| {
                                DetailSection::from_key(v.as_ref())
                            });
                            on_switch.update(cx, |this, cx| this.show_section(section, cx));
                        }),
                )
                .into_any_element()
        } else {
            div()
                .pt(px(6.))
                .text_sm()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child("Conversation")
                .into_any_element()
        };
        let top = div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(999.))
                            .bg(color.opacity(0.15))
                            .text_color(color)
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(
                                lucide(item_icon(kind, &item))
                                    .size(px(12.))
                                    .text_color(color),
                            )
                            .child(item_state_label(&item)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(c.muted_foreground)
                            .child(format!("#{}", item.number)),
                    ),
            )
            .when(!editing, |this| {
                this.child(
                    div()
                        .text_xl()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(item.title.clone()),
                )
            })
            .children(editor)
            .child(div().text_xs().text_color(c.muted_foreground).child(meta))
            .when_some(item.pull.clone(), |this, pull| {
                let head = pull.head_label();
                let style = theme.clone();
                // Another base for an open pull request, from the remote's
                // branches.
                let base_picker = match (base_menu.clone(), setting_base) {
                    (_, true) => Some(
                        div()
                            .text_color(c.muted_foreground)
                            .child("Saving…")
                            .into_any_element(),
                    ),
                    (Some(menu), false) => Some(
                        Menu::new(&menu, "Change base branch")
                            .trigger_style_with(move |button| {
                                style_button(
                                    button,
                                    false,
                                    ButtonVariant::Ghost,
                                    ButtonSize::IconSm,
                                    &style,
                                )
                            })
                            .trigger(
                                lucide(LucideIcon::ChevronDown)
                                    .size(px(14.))
                                    .text_color(c.muted_foreground),
                            )
                            .into_any_element(),
                    ),
                    (None, false) => None,
                };
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .font_family(theme.fonts.mono.clone())
                        .child(branch_chip(head, cx))
                        .child(
                            lucide(LucideIcon::ArrowRight)
                                .size(px(12.))
                                .text_color(c.muted_foreground),
                        )
                        .child(branch_chip(pull.base, cx))
                        .children(base_picker),
                )
            })
            // A fork's branch: whose it is, and whether a fix can be
            // pushed to it.
            .when_some(fork_push_note, |this, note| {
                this.child(div().text_xs().text_color(c.muted_foreground).child(note))
            })
            .when(!item.labels.is_empty() && !editing, |this| {
                this.child(labels)
            })
            // People, milestone and links as one compact block.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .children(assignees_row)
                    .children(milestone_row)
                    .children(closes_row)
                    .children(reviewers_row),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .when(item.pull.is_some(), |this| {
                        this.child(
                            Button::new("hosted.check-out")
                                .variant(ButtonVariant::Default)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::GitBranch)
                                        .size(px(14.))
                                        .text_color(c.primary_foreground),
                                )
                                .label("Check Out")
                                .disabled(!can_check_out)
                                .on_click(move |_, _, cx| {
                                    check_out.update(cx, Self::check_out);
                                }),
                        )
                        .child(
                            div()
                                .id("hosted.worktree.tip")
                                .tooltip(|_, cx| {
                                    crate::ui::tooltip::text_tooltip(
                                        "Check it out in a folder of its own, leaving this one as it is"
                                            .into(),
                                        cx,
                                    )
                                })
                                .child(
                                    Button::new("hosted.worktree")
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Sm)
                                        .child(
                                            lucide(LucideIcon::FolderGit2)
                                                .size(px(14.))
                                                .text_color(c.foreground),
                                        )
                                        .label("Open in Worktree")
                                        .disabled(!can_check_out)
                                        .on_click(move |_, _, cx| {
                                            in_worktree.update(cx, Self::check_out_in_worktree);
                                        }),
                                ),
                        )
                    })
                    .when(item.pull.is_none() && item.state == ItemState::Open, |this| {
                        this.child(
                            div()
                                .id("hosted.start-branch.tip")
                                .tooltip(|_, cx| {
                                    crate::ui::tooltip::text_tooltip(
                                        "A branch for this issue, whose pull request closes it"
                                            .into(),
                                        cx,
                                    )
                                })
                                .child(
                                    Button::new("hosted.start-branch")
                                        .variant(ButtonVariant::Default)
                                        .size(ButtonSize::Sm)
                                        .child(
                                            lucide(LucideIcon::GitBranchPlus)
                                                .size(px(14.))
                                                .text_color(c.primary_foreground),
                                        )
                                        .label("Start Branch")
                                        .on_click(move |_, _, cx| {
                                            start_branch.update(cx, Self::start_branch);
                                        }),
                                ),
                        )
                    })
                    .child(
                        Button::new("hosted.browser")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::ExternalLink)
                                    .size(px(14.))
                                    .text_color(c.foreground),
                            )
                            .label("Open in Browser")
                            .on_click(move |_, _, cx| cx.open_url(&web)),
                    )
                    // Managing the item comes after working with it, quieter.
                    .child(div().flex_1())
                    .when_some(leftover, |this, leftover| {
                        let tooltip: SharedString = if leftover.local {
                            format!("Delete {} on {} and here", leftover.branch, leftover.remote)
                        } else {
                            format!("Delete {} on {}", leftover.branch, leftover.remote)
                        }
                        .into();
                        this.child(
                            div()
                                .id("hosted.delete-branch.tip")
                                .tooltip(move |_, cx| {
                                    crate::ui::tooltip::text_tooltip(tooltip.clone(), cx)
                                })
                                .child(
                                    Button::new("hosted.delete-branch")
                                        .variant(ButtonVariant::Ghost)
                                        .size(ButtonSize::Sm)
                                        .child(
                                            lucide(LucideIcon::Trash)
                                                .size(px(14.))
                                                .text_color(c.foreground),
                                        )
                                        .label("Delete Branch")
                                        .on_click(move |_, _, cx| {
                                            delete_branch.update(cx, Self::delete_merged_branch);
                                        }),
                                ),
                        )
                    })
                    .when(!editing, |this| {
                        this.child(
                            Button::new("hosted.edit")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::Pencil)
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                )
                                .label("Edit")
                                .on_click(move |_, window, cx| {
                                    edit.update(cx, |this, cx| this.start_edit(window, cx));
                                }),
                        )
                    })
                    .when(can_set_draft && item.state == ItemState::Open, |this| {
                        this.child(
                            Button::new("hosted.to-draft")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::GitPullRequestDraft)
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                )
                                .label(if drafting {
                                    "Converting…"
                                } else {
                                    "Convert to Draft"
                                })
                                .disabled(drafting)
                                .on_click(move |_, _, cx| {
                                    to_draft.update(cx, |this, cx| this.set_draft(true, cx));
                                }),
                        )
                    })
                    .when(can_change_state, |this| {
                        this.child(
                            Button::new("hosted.toggle-open")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label(toggle_label)
                                .disabled(changing_state)
                                .on_click(move |_, _, cx| toggle.update(cx, Self::toggle_open)),
                        )
                    })
                    .when(can_close_not_planned, |this| {
                        this.child(
                            Button::new("hosted.close-not-planned")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::CircleSlash)
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                )
                                .label("Close as Not Planned")
                                .disabled(changing_state)
                                .on_click(move |_, _, cx| {
                                    not_planned.update(cx, Self::close_not_planned);
                                }),
                        )
                    }),
            )
            .children(checks_box)
            .children(draft_row)
            .children(behind_row)
            .children(blockers_box)
            .children(merge_row)
            .children(merged_here)
            .child(div().h(px(1.)).bg(c.border))
            // The editor holds the description while it is edited.
            .when(!editing, |this| this.child(body))
            .child(section_switch);
        Some(top.into_any_element())
    }
}
