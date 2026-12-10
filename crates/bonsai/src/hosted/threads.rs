//! A pull request's review threads beyond the lines they are on: read
//! with the conversation as well as with the files, listed in the
//! conversation, counted over the files with a way from one unresolved
//! thread to the next, kept under a file marked viewed while they wait,
//! and shown under the files when their file is no longer changed.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use bonsai_providers::LineComment;
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled, Window,
    canvas, div, px,
};

use crate::ui::{
    CodeText as _,
    button::{Button, ButtonSize, ButtonVariant},
    theme::UiTheme,
};

use super::{
    DetailSection, Files, HostedView,
    detail::DetailRow,
    display::when,
    fresh,
    lines::{FILE_CHUNK, capitalize, comment_lines_text, comment_rows, part_of},
    parse_time,
    rows::{Row, focused_of, hash_of},
};

/// About how tall a line of a diff draws, to scroll to one inside a row
/// of the detail pane that holds [`FILE_CHUNK`] of them.
const DIFF_LINE: f32 = 19.5;

/// About how tall a file's header draws.
const FILE_HEADER: f32 = 34.;

/// How far under the top of the pane a thread jumped to is put, so the
/// lines it is about read above it.
const JUMP_MARGIN: f32 = 64.;

/// How many frames a jump waits for its thread to be laid out before
/// it is left where the reckoning put it.
const SETTLE_FRAMES: u8 = 2;

/// A jump to a thread made by reckoning, to be set right once the
/// thread is laid out.
pub(super) struct Settle {
    number: u64,
    thread: String,
    /// The row of the detail pane the thread is in.
    row: usize,
    /// How many frames were drawn since.
    frames: u8,
}

/// About how far into its row of the pane row `placed` of a file's
/// diff is, in part `part` of the file: a little above the line, so it
/// reads in its place.
fn lines_offset(placed: Option<usize>, part: usize) -> f32 {
    let lines = placed.map_or(0, |row| row.saturating_sub(part * FILE_CHUNK));
    #[allow(clippy::cast_precision_loss)]
    let above = lines.saturating_sub(3) as f32 * DIFF_LINE;
    if part == 0 && lines > 3 {
        above + FILE_HEADER
    } else {
        above
    }
}

/// A thread of comments on a line of a pull request's diff, as the
/// conversation lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadSummary {
    /// What the host knows the thread by.
    pub thread: String,
    pub path: String,
    /// The lines it is on, as words: `line 12`, `old line 4`.
    pub lines: String,
    /// Who wrote its first comment.
    pub author: String,
    /// The first line of its first comment.
    pub first: String,
    /// How many comments follow the first.
    pub replies: usize,
    pub resolved: bool,
    /// When its first comment was written, as the host wrote it.
    pub created_at: String,
}

impl HostedView {
    /// Reads pull request `number`'s line comments for `stamp` while
    /// its conversation or its files show, and again by itself after a
    /// read that failed. One read serves both: the conversation lists
    /// the threads, Files shows them on their lines.
    pub(super) fn load_threads(
        &mut self,
        number: u64,
        stamp: &fresh::Stamp,
        cx: &mut Context<Self>,
    ) {
        // The wait after a read that failed ended while another pull
        // request showed, or the window was long behind others.
        let now = cx.background_executor().now();
        if self.thread_retries.take_due(number, now) {
            self.invalidate(number, fresh::Part::Threads);
        }
        let showing = matches!(
            self.section,
            DetailSection::Conversation | DetailSection::Files
        );
        if !showing || self.is_fresh(number, fresh::Part::Threads, stamp) {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        let stamp = stamp.clone();
        self.reading(number, fresh::Part::Threads, stamp.clone());
        let edits = self.edits;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let comments = provider
                .line_comments(&api, &target.full_name, number)
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.is_fresh(number, fresh::Part::Threads, &stamp) {
                    return;
                }
                if this.edits != edits {
                    // Asked before a line comment was sent or changed
                    // here, so it may lack it: read again.
                    this.invalidate(number, fresh::Part::Threads);
                    cx.notify();
                    return;
                }
                // Read by themselves: no longer waiting for the
                // conversation's read.
                this.threads_follow.remove(&number);
                match comments {
                    Ok(comments) => {
                        this.set_line_comments(number, comments);
                        this.thread_retries.succeeded(number);
                    }
                    // The threads still show, as they were last read,
                    // under a line saying so. They are read again by
                    // themselves when that may work, later each time,
                    // and not while the window is long behind others:
                    // before, a host that went on refusing was asked
                    // every five minutes for as long as Bonsai was open.
                    Err(error) => {
                        this.part_failed(
                            |this| &mut this.thread_retries,
                            number,
                            &error,
                            |this, number, cx| {
                                this.invalidate(number, fresh::Part::Threads);
                                this.load_files(cx);
                            },
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Why the threads the conversation lists for pull request `number`
    /// are as they were last read, when reading them again failed. Not
    /// when the conversation says the same of itself, for the same
    /// reason: where both are one read, one line says it.
    pub(super) fn threads_stale(&self, number: u64) -> Option<&str> {
        self.line_comments_stale(number)
            .filter(|why| self.conversation_stale(number) != Some(*why))
    }

    /// Pull request `number`'s line comments, as just read.
    pub(super) fn set_line_comments(&mut self, number: u64, comments: Vec<LineComment>) {
        self.thread_index.get_mut().remove(&number);
        self.line_comments.insert(number, comments);
    }

    /// Pull request `number`'s line comments, to change in place: one
    /// sent, edited, deleted or resolved from here.
    pub(super) fn line_comments_mut(&mut self, number: u64) -> &mut Vec<LineComment> {
        self.thread_index.get_mut().remove(&number);
        self.line_comments.entry(number).or_default()
    }

    /// Pull request `number`'s files, as just read, being read or
    /// failed.
    pub(super) fn set_files(&mut self, number: u64, files: Files) {
        self.thread_index.get_mut().remove(&number);
        self.files.insert(number, files);
    }

    /// What is worked out of pull request `number`'s line comments and
    /// files for every frame: its threads as the conversation lists
    /// them, the unresolved ones in Files' order, the comments of each
    /// file and those on files no longer changed. Worked out once for
    /// each read of the line comments or the files, and each change
    /// made to them here. Before, every frame walked all the comments
    /// again for the conversation's rows, and once more for each row
    /// that draws a thread.
    pub(super) fn thread_index(&self, number: u64) -> Rc<ThreadIndex> {
        if let Some(index) = self.thread_index.borrow().get(&number) {
            return index.clone();
        }
        #[cfg(test)]
        self.thread_index_builds
            .set(self.thread_index_builds.get() + 1);
        let files = match self.files(number) {
            Some(Files::Loaded(files)) => Some(files.as_slice()),
            _ => None,
        };
        let index = Rc::new(ThreadIndex::new(self.line_comments(number), files));
        self.thread_index.borrow_mut().insert(number, index.clone());
        index
    }

    /// How many times what is worked out of the line comments was
    /// worked out again.
    #[cfg(test)]
    pub(crate) fn thread_index_builds(&self) -> usize {
        self.thread_index_builds.get()
    }

    /// The threads on pull request `number`'s diff, as the conversation
    /// lists them.
    #[must_use]
    pub fn review_threads(&self, number: u64) -> Vec<ThreadSummary> {
        self.thread_index(number).summaries.clone()
    }

    /// The unresolved threads of pull request `number`, as Files shows
    /// them from its top: by file, then by line, with those on files no
    /// longer changed last.
    #[must_use]
    pub fn unresolved_threads(&self, number: u64) -> Vec<String> {
        self.thread_index(number).unresolved.clone()
    }

    /// The thread last jumped to on the selected pull request.
    #[must_use]
    pub fn focused_thread(&self) -> Option<&str> {
        let (number, thread) = self.thread_focus.as_ref()?;
        (Some(*number) == self.selected).then_some(thread.as_str())
    }

    /// Shows thread `thread` of the selected pull request where it is
    /// in Files: under its line, under its folded file, or under the
    /// files when its file is no longer changed.
    pub fn show_thread(&mut self, thread: &str, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        self.thread_focus = Some((number, thread.to_owned()));
        // A resolved one is unfolded: it was asked for.
        self.expanded_threads.insert(thread.to_owned());
        *self.thread_jump.borrow_mut() = Some((number, thread.to_owned()));
        self.show_section(DetailSection::Files, cx);
    }

    /// Shows the unresolved thread after the one last shown, or before
    /// it: around from the last to the first.
    pub fn show_unresolved(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        let index = self.thread_index(number);
        let open = &index.unresolved;
        if open.is_empty() {
            return;
        }
        let at = self
            .focused_thread()
            .and_then(|focus| open.iter().position(|thread| thread == focus));
        let next = match (at, forward) {
            (None, true) => 0,
            (None, false) => open.len() - 1,
            (Some(at), true) => (at + 1) % open.len(),
            (Some(at), false) => (at + open.len() - 1) % open.len(),
        };
        let thread = open[next].clone();
        self.show_thread(&thread, cx);
    }

    /// Shows the selected pull request's first unresolved thread in
    /// Files: what "N conversations are unresolved" leads to. Its files
    /// alone when none is known here (the host counts threads this
    /// account can't see, or they aren't read yet).
    pub fn show_first_unresolved(&mut self, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        match self.thread_index(number).unresolved.first() {
            Some(thread) => self.show_thread(thread, cx),
            None => self.show_section(DetailSection::Files, cx),
        }
    }

    /// The row of the detail pane, among `rows` of pull request
    /// `number`'s Files, that holds the thread to jump to, and about
    /// how far into the row it is; once, as the rows first hold it.
    ///
    /// How far is only reckoned, from the lines above it: the cards
    /// of other threads, a box that is open and lines that wrap all
    /// add to it. So the jump is set right once the row is laid out
    /// and the thread's place in it is known (see
    /// [`Self::settle_thread_jump`]). Before, the reckoning was all
    /// there was, and it took a file short enough for one row to start
    /// at the thread.
    ///
    /// A jump isn't kept for files that couldn't be read: it would
    /// take the pane from wherever it is once they are.
    pub(super) fn take_thread_jump(
        &self,
        number: u64,
        rows: &[Row<DetailRow>],
    ) -> Option<(usize, f32)> {
        let mut pending = self.thread_jump.borrow_mut();
        let (for_number, thread) = pending.as_ref()?;
        if *for_number != number {
            *pending = None;
            return None;
        }
        // Not before the files and the threads are in.
        let files = match self.files(number) {
            Some(Files::Loaded(files)) => files,
            Some(Files::Failed(_)) => {
                *pending = None;
                return None;
            }
            _ => return None,
        };
        let comments = self.line_comments(number);
        let Some(root) = comments.iter().find(|comment| comment.thread == *thread) else {
            if self.line_comments.contains_key(&number) {
                *pending = None;
            }
            return None;
        };
        let row_of = |wanted: DetailRow| rows.iter().position(|row| row.row == wanted);
        let found = match files.iter().position(|file| file.path == root.path) {
            None => row_of(DetailRow::OrphanThreads).map(|at| (at, 0.)),
            Some(i) => {
                let facts = self
                    .file_facts
                    .get(&number)
                    .filter(|facts| facts.len() == files.len())
                    .map(|facts| &facts[i]);
                let parts = rows
                    .iter()
                    .filter(|row| matches!(row.row, DetailRow::File(file, _) if file == i))
                    .count();
                // A file marked viewed draws no lines: its threads are
                // under its header.
                let viewed = facts.is_some_and(|facts| {
                    self.viewed_key(number).is_some_and(|key| {
                        self.progress
                            .is_viewed_at(&key, number, &root.path, &facts.mark)
                    })
                });
                let on_file: Vec<&LineComment> = comments
                    .iter()
                    .filter(|comment| comment.path == root.path)
                    .collect();
                // Also in a file that is one row of the pane.
                let placed = match (files[i].patch.as_deref(), facts) {
                    (Some(patch), Some(facts)) if !viewed => on_file
                        .iter()
                        .position(|comment| std::ptr::eq(*comment, root))
                        .and_then(|at| comment_rows(patch, &facts.numbers, &on_file)[at]),
                    _ => None,
                };
                let part = if parts > 1 { part_of(placed, parts) } else { 0 };
                row_of(DetailRow::File(i, part)).map(|at| (at, lines_offset(placed, part)))
            }
        };
        if let Some((row, _)) = found {
            *self.thread_settle.borrow_mut() = Some(Settle {
                number,
                thread: thread.clone(),
                row,
                frames: 0,
            });
        }
        *pending = None;
        found
    }

    /// A frame of Files is drawn: a jump whose thread wasn't laid out
    /// in the frames since it was made isn't set right any more, so it
    /// can't take the pane back later.
    pub(super) fn age_thread_settle(&self) {
        let mut settle = self.thread_settle.borrow_mut();
        match settle.as_mut() {
            Some(waiting) if waiting.frames < SETTLE_FRAMES => waiting.frames += 1,
            _ => *settle = None,
        }
    }

    /// No thread is being jumped to: the pull request or the section
    /// changed under it.
    pub(super) fn drop_thread_jump(&self) {
        self.thread_jump.take();
        self.thread_settle.take();
    }

    /// What marks where thread `thread` starts, when it was just
    /// jumped to by reckoning: nothing to see, but once it is laid
    /// out its place is known, and the pane is put right on it.
    pub(super) fn thread_marker(&self, view: &Entity<Self>, thread: &str) -> Option<AnyElement> {
        let settle = self.thread_settle.borrow();
        let settle = settle.as_ref()?;
        if Some(settle.number) != self.selected || settle.thread != thread {
            return None;
        }
        let view = view.downgrade();
        let thread = thread.to_owned();
        Some(
            canvas(
                move |bounds, window, cx| {
                    let top = bounds.top();
                    // Once the frame is laid out: the list knows its
                    // rows' places then.
                    window.defer(cx, move |_, cx| {
                        if let Some(view) = view.upgrade() {
                            view.update(cx, |this, cx| this.settle_thread_jump(&thread, top, cx));
                        }
                    });
                },
                |_, (), _, _| {},
            )
            .w_full()
            .h(px(0.))
            .into_any_element(),
        )
    }

    /// Thread `thread`, just jumped to, was laid out with its top at
    /// `top` in the window: scrolls so that it is a little under the
    /// top of the pane, wherever the reckoning had put it.
    fn settle_thread_jump(&mut self, thread: &str, top: Pixels, cx: &mut Context<Self>) {
        let waiting = self
            .thread_settle
            .borrow_mut()
            .take_if(|settle| Some(settle.number) == self.selected && settle.thread == thread);
        let Some(settle) = waiting else {
            return;
        };
        let Some(row_top) = self.detail_list.row_top(settle.row) else {
            return;
        };
        let offset = (f32::from(top - row_top) - JUMP_MARGIN).max(0.);
        self.detail_list.scroll_to(settle.row, offset);
        cx.notify();
    }

    /// The comments of the threads that still show under the file at
    /// `path` of pull request `number` once it is marked viewed: those
    /// unresolved, those written in since it was marked here, and the
    /// one jumped to. Before, a viewed file hid them all, and a reply
    /// showed nowhere.
    pub(super) fn threads_kept_when_viewed(&self, number: u64, path: &str) -> Vec<&LineComment> {
        let index = self.thread_index(number);
        // Only this file's comments are looked at, and when each was
        // written was read once, not on every frame.
        let Some(on_file) = index.by_path.get(path) else {
            return Vec::new();
        };
        let comments = self.line_comments(number);
        let viewed_at = self
            .viewed_key(number)
            .and_then(|key| self.progress.viewed_at(&key, number, path))
            .map(|at| std::time::UNIX_EPOCH + std::time::Duration::from_secs(at));
        let focus = self
            .thread_focus
            .as_ref()
            .filter(|(n, _)| *n == number)
            .map(|(_, thread)| thread.as_str());
        let kept: HashSet<&str> = on_file
            .iter()
            .filter_map(|&at| Some((comments.get(at)?, index.written.get(at)?)))
            .filter(|(comment, written)| {
                !comment.resolved
                    || focus == Some(comment.thread.as_str())
                    || viewed_at.is_some_and(|at| written.is_some_and(|written| written > at))
            })
            .map(|(comment, _)| comment.thread.as_str())
            .collect();
        if kept.is_empty() {
            return Vec::new();
        }
        on_file
            .iter()
            .filter_map(|&at| comments.get(at))
            .filter(|comment| kept.contains(comment.thread.as_str()))
            .collect()
    }

    /// The line comments of pull request `number` on files it doesn't
    /// change, as far as its files are read: its diff has no line to
    /// show them under.
    pub(super) fn orphan_comments(&self, number: u64) -> Vec<&LineComment> {
        let index = self.thread_index(number);
        let comments = self.line_comments(number);
        index
            .orphans
            .iter()
            .filter_map(|&at| comments.get(at))
            .collect()
    }

    /// The row of the detail pane under pull request `number`'s files
    /// that holds the threads on files it no longer changes, when there
    /// are any, with the box open under one of them.
    pub(super) fn orphan_row(
        &self,
        number: u64,
        window: &Window,
        cx: &App,
    ) -> Option<Row<DetailRow>> {
        let orphans = self.orphan_comments(number);
        if orphans.is_empty() {
            return None;
        }
        let mut inputs = Vec::new();
        if let (Some(composer), Some((n, thread))) = (&self.line_composer, &self.reply_thread)
            && *n == number
            && orphans.iter().any(|comment| comment.thread == *thread)
        {
            inputs.push(composer.focus_handle(cx));
        }
        if let Some((n, id, editor)) = &self.comment_edit
            && *n == number
            && orphans.iter().any(|comment| comment.comment.id == *id)
        {
            inputs.push(editor.focus_handle(cx));
        }
        let stamp = hash_of((
            orphans.len(),
            orphans
                .iter()
                .map(|comment| comment.comment.body.len())
                .sum::<usize>(),
            orphans.iter().filter(|comment| comment.resolved).count(),
        ));
        Some(
            Row::new(DetailRow::OrphanThreads, "threads off the diff")
                .stamped(stamp)
                .restless()
                .focusable(focused_of(inputs, window)),
        )
    }

    /// The threads on files pull request `number` no longer changes,
    /// each under its file's path.
    pub(super) fn render_orphans(view: &Entity<Self>, number: u64, cx: &App) -> Option<AnyElement> {
        let this = view.read(cx);
        let orphans = this.orphan_comments(number);
        if orphans.is_empty() {
            return None;
        }
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        // With only the first files listed, theirs may be among the
        // rest.
        let title = if this.has_more_files(number) {
            "On files not shown here"
        } else {
            "On files no longer changed"
        };
        let mut paths: Vec<&str> = Vec::new();
        for comment in &orphans {
            if !paths.contains(&comment.path.as_str()) {
                paths.push(&comment.path);
            }
        }
        let mut group = div()
            .id("hosted.threads.orphans")
            .debug_selector(|| "hosted.threads.orphans".into())
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(c.border)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .bg(c.muted)
                    .text_xs()
                    .child(
                        lucide(LucideIcon::MessagesSquare)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    )
                    .child(div().flex_1().child(title)),
            );
        for path in paths {
            let on_path: Vec<&LineComment> = orphans
                .iter()
                .filter(|comment| comment.path == path)
                .copied()
                .collect();
            group = group
                .child(
                    div()
                        .px(px(10.))
                        .pt(px(8.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .code_font(&theme.fonts.mono)
                        .child(path.to_owned()),
                )
                .children(Self::render_threads(view, &on_path, &theme, cx));
        }
        Some(group.pb(px(4.)).into_any_element())
    }

    /// How many threads of pull request `number` are unresolved, over
    /// its files, with a way to the one before and the one after.
    pub(super) fn render_unresolved_nav(
        view: &Entity<Self>,
        number: u64,
        theme: &UiTheme,
        cx: &App,
    ) -> Option<AnyElement> {
        let this = view.read(cx);
        let index = this.thread_index(number);
        let open = &index.unresolved;
        if open.is_empty() {
            return None;
        }
        let c = &theme.colors;
        let at = this
            .focused_thread()
            .and_then(|focus| open.iter().position(|thread| thread == focus));
        let text = match (at, open.len()) {
            (Some(at), count) => format!("{} of {count} unresolved", at + 1),
            (None, 1) => "1 unresolved thread".to_owned(),
            (None, count) => format!("{count} unresolved threads"),
        };
        let (previous, next) = (view.clone(), view.clone());
        Some(
            div()
                .debug_selector(|| "hosted.threads.unresolved".into())
                .flex()
                .items_center()
                .gap(px(6.))
                .text_xs()
                .child(
                    lucide(LucideIcon::MessagesSquare)
                        .size(px(14.))
                        .text_color(c.warning),
                )
                .child(div().flex_1().child(text))
                .child(
                    Button::new("hosted.threads.previous")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconSm)
                        .aria_label("Previous unresolved thread")
                        .child(
                            lucide(LucideIcon::ChevronUp)
                                .size(px(14.))
                                .text_color(c.muted_foreground),
                        )
                        .on_click(move |_, _, cx| {
                            previous.update(cx, |this, cx| this.show_unresolved(false, cx));
                        }),
                )
                .child(
                    Button::new("hosted.threads.next")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconSm)
                        .aria_label("Next unresolved thread")
                        .child(
                            lucide(LucideIcon::ChevronDown)
                                .size(px(14.))
                                .text_color(c.muted_foreground),
                        )
                        .on_click(move |_, _, cx| {
                            next.update(cx, |this, cx| this.show_unresolved(true, cx));
                        }),
                )
                .into_any_element(),
        )
    }

    /// Thread `thread` of pull request `number` in its conversation:
    /// where it is, how it starts, how many replies it has and whether
    /// it is resolved. A click shows it in Files.
    pub(super) fn render_thread_row(
        view: &Entity<Self>,
        number: u64,
        at: usize,
        cx: &App,
    ) -> Option<AnyElement> {
        let this = view.read(cx);
        let index = this.thread_index(number);
        let thread = index.summaries.get(at)?;
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let open = view.clone();
        let id = thread.thread.clone();
        let selector = format!("hosted.conversation.thread.{}", thread.thread);
        let replies = match thread.replies {
            0 => "No replies".to_owned(),
            1 => "1 reply".to_owned(),
            count => format!("{count} replies"),
        };
        let (icon, color, state) = if thread.resolved {
            (LucideIcon::CircleCheck, c.success, "Resolved")
        } else {
            (LucideIcon::MessagesSquare, c.warning, "Unresolved")
        };
        Some(
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector)
                .flex()
                .items_start()
                .gap(px(8.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(c.border)
                .cursor_pointer()
                .hover(|row| row.bg(c.muted))
                .on_click(move |_, _, cx| {
                    open.update(cx, |this, cx| this.show_thread(&id, cx));
                })
                .child(
                    div()
                        .pt(px(1.))
                        .child(lucide(icon).size(px(14.)).text_color(color)),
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
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_xs()
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .code_font(&theme.fonts.mono)
                                        .child(thread.path.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(c.muted_foreground)
                                        .child(capitalize(&thread.lines)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .text_sm()
                                .child(
                                    div()
                                        .flex_none()
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .child(thread.author.clone()),
                                )
                                .child(div().min_w_0().truncate().child(thread.first.clone())),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(format!(
                                    "{state} · {replies} · {}",
                                    when(&thread.created_at)
                                )),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child("Show in Files"),
                )
                .into_any_element(),
        )
    }
}

/// What a pull request's line comments and files come to, worked out
/// once for each read of either (see [`HostedView::thread_index`]).
/// Comments are named by their place among the line comments.
pub(super) struct ThreadIndex {
    /// Its threads as the conversation lists them, in the order they
    /// were first read in.
    pub(super) summaries: Vec<ThreadSummary>,
    /// The unresolved threads, as Files shows them from its top.
    pub(super) unresolved: Vec<String>,
    /// The comments on each file.
    by_path: HashMap<String, Vec<usize>>,
    /// Those on files the pull request doesn't change, as far as its
    /// files are read.
    orphans: Vec<usize>,
    /// When each comment was written, where the host's time reads.
    written: Vec<Option<std::time::SystemTime>>,
}

impl ThreadIndex {
    fn new(comments: &[LineComment], files: Option<&[bonsai_providers::ChangedFile]>) -> Self {
        // The first comment of each thread, and how many it has.
        let mut roots: Vec<usize> = Vec::new();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        let mut by_path: HashMap<String, Vec<usize>> = HashMap::new();
        for (at, comment) in comments.iter().enumerate() {
            let count = counts.entry(comment.thread.as_str()).or_default();
            if *count == 0 {
                roots.push(at);
            }
            *count += 1;
            match by_path.get_mut(comment.path.as_str()) {
                Some(on_file) => on_file.push(at),
                None => {
                    by_path.insert(comment.path.clone(), vec![at]);
                }
            }
        }
        let summaries = roots
            .iter()
            .map(|&at| {
                let root = &comments[at];
                let count = counts.get(root.thread.as_str()).copied().unwrap_or(1);
                summary_of(root, count.saturating_sub(1))
            })
            .collect();
        let file_at: HashMap<&str, usize> = files
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(i, file)| (file.path.as_str(), i))
            .collect();
        let mut open: Vec<(usize, u32, usize)> = roots
            .iter()
            .filter(|at| !comments[**at].resolved)
            .map(|&at| {
                let root = &comments[at];
                (
                    file_at
                        .get(root.path.as_str())
                        .copied()
                        .unwrap_or(usize::MAX),
                    root.line.or(root.old_line).unwrap_or(u32::MAX),
                    at,
                )
            })
            .collect();
        open.sort_unstable();
        let unresolved = open
            .into_iter()
            .map(|(.., at)| comments[at].thread.clone())
            .collect();
        let orphans = match files {
            Some(_) => comments
                .iter()
                .enumerate()
                .filter(|(_, comment)| !file_at.contains_key(comment.path.as_str()))
                .map(|(at, _)| at)
                .collect(),
            None => Vec::new(),
        };
        let written = comments
            .iter()
            .map(|comment| parse_time(&comment.comment.created_at))
            .collect();
        Self {
            summaries,
            unresolved,
            by_path,
            orphans,
            written,
        }
    }
}

/// The thread that starts with `root` and has `replies` more comments,
/// as the conversation lists it.
fn summary_of(root: &LineComment, replies: usize) -> ThreadSummary {
    ThreadSummary {
        thread: root.thread.clone(),
        path: root.path.clone(),
        lines: comment_lines_text(root),
        author: root.comment.author.name().to_owned(),
        first: root
            .comment
            .body
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .to_owned(),
        replies,
        resolved: root.resolved,
        created_at: root.comment.created_at.clone(),
    }
}
