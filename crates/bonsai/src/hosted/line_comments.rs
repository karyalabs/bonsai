//! Commenting on a diff's lines: picking a line or a range of lines, the
//! line composer, threads with their replies and resolving, and suggested
//! changes.

use bonsai_providers::{LineComment, LineTarget, ProviderKind};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::account_provider,
    ui::{
        CodeText as _,
        button::{Button, ButtonSize, ButtonVariant},
        menu::MenuItem,
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
    },
};

use super::{
    Availability, Files, HostedView, SuggestedChange,
    conversation::CommentState,
    display::when,
    line_text,
    lines::{
        capitalize, comment_lines_text, line_numbers_iter, split_suggestion, suggested_change,
        target_lines_text,
    },
    range_target,
};

/// Lines of a file's diff picked with the pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LineSelection {
    number: u64,
    path: String,
    /// The row the picking started on.
    anchor: usize,
    /// The first and last rows picked.
    rows: (usize, usize),
}

impl HostedView {
    /// Whether this account can edit and delete its line comment
    /// `comment` from here.
    #[must_use]
    pub fn can_edit_line_comment(&self, comment: &LineComment) -> bool {
        !comment.comment.id.is_empty()
            && self
                .me()
                .is_some_and(|me| comment.comment.author.username.eq_ignore_ascii_case(me))
            && self
                .session()
                .is_ok_and(|(_, _, provider)| provider.can_edit_line_comments())
    }

    /// The new line comment's editor.
    #[must_use]
    pub fn line_composer(&self) -> Option<&Entity<TextareaState>> {
        self.line_composer.as_ref()
    }

    /// The lines the new line comment's box is open on.
    #[must_use]
    pub fn line_target(&self) -> Option<&LineTarget> {
        self.line_target.as_ref().map(|(_, target)| target)
    }

    /// Whether a box is open under a line of a diff, for a new comment
    /// or a reply.
    #[must_use]
    pub fn has_line_box(&self) -> bool {
        self.line_target.is_some() || self.reply_thread.is_some()
    }

    /// Opens a comment box under a line of the selected pull request's diff,
    /// or closes it with `None`.
    pub fn set_line_target(&mut self, target: Option<LineTarget>, cx: &mut Context<Self>) {
        self.line_target = self.selected.zip(target);
        self.line_selection = None;
        self.reply_thread = None;
        self.action_error = None;
        cx.notify();
    }

    /// Whether a line comment can cover several lines on this host.
    #[must_use]
    pub fn can_comment_on_line_ranges(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone())
                    .can_comment_on_line_ranges()
            }
            _ => false,
        }
    }

    /// Picks lines `anchor` to `head` (rows of the diff of the selected
    /// pull request's file at `path`, counted from its first `@@`) and
    /// opens the comment box under the last. The lines stay in the
    /// anchor's hunk, and on a host without ranges only `head` is picked.
    pub fn select_lines(&mut self, path: &str, anchor: usize, head: usize, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        let Some(Files::Loaded(files)) = self.files(number) else {
            return;
        };
        let Some(at) = files.iter().position(|f| f.path == path) else {
            return;
        };
        let file = &files[at];
        let anchor = if self.can_comment_on_line_ranges() {
            anchor
        } else {
            head
        };
        // From the file's facts, worked out once as its diff came, when
        // they are of these files: no walk of a long diff per pick.
        let facts = self
            .file_facts
            .get(&number)
            .filter(|facts| facts.len() == files.len())
            .map(|facts| &facts[at])
            .filter(|facts| {
                file.patch
                    .as_deref()
                    .is_some_and(|patch| facts.is_of(patch))
            });
        let picked = match facts {
            Some(facts) => facts.range_target(file, anchor, head),
            None => range_target(file, anchor, head),
        };
        let Some((rows, target)) = picked else {
            return;
        };
        // A held-back comment being moved takes the line picked.
        if let Some((moving, id)) = self.moving_draft
            && moving == number
        {
            self.place_draft(number, id, target, cx);
            return;
        }
        let selection = LineSelection {
            number,
            path: path.to_owned(),
            anchor,
            rows,
        };
        if self.line_selection.as_ref() == Some(&selection)
            && self.line_target.as_ref().is_some_and(|(_, t)| *t == target)
        {
            return;
        }
        self.line_target = Some((number, target));
        self.line_selection = Some(selection);
        self.reply_thread = None;
        self.action_error = None;
        self.update_line_menu(cx);
        cx.notify();
    }

    /// Picks lines from the pointer: a press starts at `row`, Shift
    /// extends the lines already picked to it, and so does moving while
    /// pressed.
    fn pick_line(&mut self, path: &str, row: usize, extend: bool, cx: &mut Context<Self>) {
        let anchor = self
            .line_selection
            .as_ref()
            .filter(|s| extend && Some(s.number) == self.selected && s.path == path)
            .map_or(row, |s| s.anchor);
        self.select_lines(path, anchor, row, cx);
    }

    /// The rows of a file's diff the picked lines cover, first and last.
    #[must_use]
    pub fn selected_rows(&self, number: u64, path: &str) -> Option<(usize, usize)> {
        self.line_selection
            .as_ref()
            .filter(|s| s.number == number && s.path == path)
            .map(|s| s.rows)
    }

    fn update_line_menu(&mut self, cx: &mut Context<Self>) {
        let Some((_, target)) = &self.line_target else {
            return;
        };
        let label = target_lines_text(target);
        let comment = cx.entity().downgrade();
        let mut items = vec![
            MenuItem::new(
                "hosted.line-menu.comment",
                format!("Comment on {}", capitalize(&label)),
            )
            .icon(LucideIcon::MessageSquarePlus)
            .on_click(move |_, window, cx| {
                let _ = comment.update(cx, |this, cx| this.focus_line_composer(window, cx));
            }),
        ];
        if self.can_suggest() && self.target_lines_text().is_some() {
            let suggest = cx.entity().downgrade();
            items.push(
                MenuItem::new("hosted.line-menu.suggest", "Suggest a Change")
                    .icon(LucideIcon::FilePenLine)
                    .on_click(move |_, window, cx| {
                        let _ = suggest.update(cx, |this, cx| this.insert_suggestion(window, cx));
                    }),
            );
        }
        self.line_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    fn focus_line_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(composer) = &self.line_composer {
            composer.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Opens a reply box under a line comment thread, or closes it.
    pub fn set_reply_thread(&mut self, thread: Option<String>, cx: &mut Context<Self>) {
        // Not where the host takes no replies.
        let thread = thread.filter(|_| self.can_reply_to_threads());
        self.reply_thread = self.selected.zip(thread);
        self.line_target = None;
        self.line_selection = None;
        self.action_error = None;
        cx.notify();
    }

    /// Whether threads can be resolved and reopened from here, asked
    /// without reading the account's token, since it is shown on every
    /// frame. Not on Gitea and Forgejo, whose API has no way to: the
    /// button was there, and every press of it failed.
    #[must_use]
    pub fn can_resolve_threads(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone())
                    .can_resolve_threads()
            }
            _ => false,
        }
    }

    /// Whether a line comment thread takes replies from here, asked as
    /// [`Self::can_resolve_threads`] is. Not on Gitea and Forgejo, whose
    /// API has no way to: Reply was there, and every reply failed.
    #[must_use]
    pub fn can_reply_to_threads(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone())
                    .can_reply_to_threads()
            }
            _ => false,
        }
    }

    /// Shows a resolved thread in full, or folds it again.
    pub fn toggle_thread_expanded(&mut self, thread: &str, cx: &mut Context<Self>) {
        if !self.expanded_threads.remove(thread) {
            self.expanded_threads.insert(thread.to_owned());
        }
        cx.notify();
    }

    /// Resolves a line comment thread of the selected pull request, or
    /// reopens it when resolved.
    pub fn toggle_thread_resolved(&mut self, thread: &str, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        let Some(current) = self
            .line_comments(number)
            .iter()
            .find(|c| c.thread == thread)
            .map(|c| c.resolved)
        else {
            return;
        };
        if self.resolving.is_some() || !self.can_resolve_threads() {
            return;
        }
        let (repo, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let thread = thread.to_owned();
        self.resolving = Some(thread.clone());
        self.action_error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_thread_resolved(&api, &repo.full_name, number, &thread, !current)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.resolving = None;
                match result {
                    Ok(()) => {
                        this.edits += 1;
                        for comment in this.line_comments_mut(number) {
                            if comment.thread == thread {
                                comment.resolved = !current;
                            }
                        }
                        this.expanded_threads.remove(&thread);
                        this.refresh_readiness(number, cx);
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Sends the line composer's text as a reply in the chosen thread.
    pub fn send_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((number, thread)), Some(composer)) =
            (self.reply_thread.clone(), self.line_composer.clone())
        else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if body.is_empty() || self.posting_line.is_some() {
            return;
        }
        let Some(root) = self
            .line_comments(number)
            .iter()
            .find(|c| c.thread == thread)
            .cloned()
        else {
            return;
        };
        let (repo, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        self.posting_line = Some(number);
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = provider
                .reply_to_thread(&api, &repo.full_name, number, &thread, &body)
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.posting_line = None;
                match result {
                    Ok(comment) => {
                        this.edits += 1;
                        let comments = this.line_comments_mut(number);
                        // After the thread's last comment.
                        let at = comments
                            .iter()
                            .rposition(|c| c.thread == thread)
                            .map_or(comments.len(), |i| i + 1);
                        comments.insert(at, LineComment { comment, ..root });
                        this.reply_thread = None;
                        composer.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Sends the line composer's text as a comment on the chosen line.
    pub fn send_line_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((number, target)), Some(composer)) =
            (self.line_target.clone(), self.line_composer.clone())
        else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if body.is_empty() || self.posting_line.is_some() {
            return;
        }
        let Some(sha) = self
            .items
            .iter()
            .find(|i| i.number == number)
            .and_then(|i| i.pull.as_ref())
            .and_then(|p| p.head_sha.clone())
        else {
            // Said, not skipped: before, the button did nothing.
            self.action_error = Some((number, super::review::NO_HEAD.into()));
            cx.notify();
            return;
        };
        let (repo, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        self.posting_line = Some(number);
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = provider
                .add_line_comment(&api, &repo.full_name, number, &sha, &target, &body)
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.posting_line = None;
                match result {
                    Ok(comment) => {
                        this.edits += 1;
                        this.line_comments_mut(number).push(comment);
                        this.line_target = None;
                        this.line_selection = None;
                        composer.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The text of the lines the line composer is open on, when they start
    /// and end on the new side of the diff: what a suggested change starts
    /// from. Removed lines in between are left out.
    #[must_use]
    pub fn target_lines_text(&self) -> Option<String> {
        let (number, target) = self.line_target.as_ref()?;
        let last = target.new_line?;
        let first = match target.start {
            Some(start) => start.new_line?,
            None => last,
        };
        let Some(Files::Loaded(files)) = self.files(*number) else {
            return None;
        };
        let patch = files
            .iter()
            .find(|f| f.path == target.path)?
            .patch
            .as_ref()?;
        let lines: Vec<&str> = patch
            .lines()
            .zip(line_numbers_iter(patch))
            .filter(|(line, (_, new))| {
                new.is_some_and(|n| (first..=last).contains(&n)) && !line.starts_with('-')
            })
            .map(|(line, _)| line_text(line))
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// Whether the host turns a ```` ```suggestion ```` block into a change
    /// the author can apply.
    fn can_suggest(&self) -> bool {
        matches!(
            self.provider_kind(),
            Some(ProviderKind::GitHub | ProviderKind::GitLab)
        )
    }

    /// Puts a suggested change for the lines into the line composer,
    /// starting from the lines as they are, after anything already written.
    pub fn insert_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(lines), Some(composer)) = (self.target_lines_text(), self.line_composer.clone())
        else {
            return;
        };
        // GitHub replaces the comment's lines; GitLab counts the lines
        // above the comment's last line that the change replaces too.
        let above = self
            .line_target
            .as_ref()
            .and_then(|(_, t)| Some(t.new_line? - t.start?.new_line?))
            .unwrap_or(0);
        let fence = if above > 0 && self.provider_kind() == Some(ProviderKind::GitLab) {
            format!("```suggestion:-{above}+0")
        } else {
            "```suggestion".to_owned()
        };
        let current = composer.read(cx).value().to_string();
        let block = format!("{fence}\n{lines}\n```");
        let next = if current.trim().is_empty() {
            block
        } else {
            format!("{}\n\n{block}", current.trim_end())
        };
        composer.update(cx, |input, cx| {
            input.set_value(next, window, cx);
            input.focus(window, cx);
        });
    }

    /// Writes a reviewer's suggested change into the file, checking first
    /// that its lines still read as they did on the reviewed commit.
    pub fn apply_suggestion(&mut self, change: SuggestedChange, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let reviewed = item.pull.as_ref().and_then(|p| p.head_sha.clone());
        self.model.update(cx, |model, cx| {
            model.run(
                format!("Apply suggestion to {}", change.path),
                move |repository| {
                    // The reviewed commit, or HEAD when it hasn't been
                    // fetched: the lines are checked against it either way.
                    let git = repository.git();
                    let revision = reviewed
                        .filter(|sha| {
                            git.run(
                                &git.command([
                                    "rev-parse",
                                    "--verify",
                                    "--quiet",
                                    &format!("{sha}^{{commit}}"),
                                ])
                                .cwd(repository.root()),
                            )
                            .is_ok()
                        })
                        .unwrap_or_else(|| "HEAD".to_owned());
                    repository.apply_suggestion(
                        &revision,
                        &change.path,
                        change.start,
                        change.end,
                        &change.text,
                    )
                },
                cx,
            );
        });
    }

    /// Lets the pointer pick a diff line to comment on: a press picks it,
    /// Shift or dragging picks the lines from the first one to it, and a
    /// right click offers to comment on them.
    pub(super) fn pickable_line(
        element: gpui_kit::Stateful<gpui_kit::Div>,
        view: &Entity<Self>,
        path: &str,
        row: usize,
        picked: Option<(usize, usize)>,
        theme: &UiTheme,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let c = &theme.colors;
        let (press, drag, release, menu) = (view.clone(), view.clone(), view.clone(), view.clone());
        let (press_path, drag_path, menu_path) =
            (path.to_owned(), path.to_owned(), path.to_owned());
        let is_picked = picked.is_some_and(|(a, b)| (a..=b).contains(&row));
        element
            .cursor_pointer()
            .when(!is_picked, |element| {
                element.hover(|element| element.bg(gpui_kit::Hsla::from(c.primary).opacity(0.08)))
            })
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                let extend = event.modifiers.shift;
                press.update(cx, |this, cx| {
                    this.picking_lines = true;
                    this.pick_line(&press_path, row, extend, cx);
                });
            })
            .on_mouse_move(move |event, _, cx| {
                // A drag stays in the file it started in.
                let picking = event.pressed_button == Some(MouseButton::Left) && {
                    let this = drag.read(cx);
                    this.picking_lines
                        && this
                            .line_selection
                            .as_ref()
                            .is_some_and(|s| s.path == drag_path)
                };
                if picking {
                    drag.update(cx, |this, cx| this.pick_line(&drag_path, row, true, cx));
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                release.update(cx, |this, cx| {
                    this.picking_lines = false;
                    cx.notify();
                });
            })
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                let position = event.position;
                menu.update(cx, |this, cx| {
                    // A right click outside the picked lines picks its own.
                    if !is_picked {
                        this.pick_line(&menu_path, row, false, cx);
                    }
                    this.update_line_menu(cx);
                    this.line_menu
                        .update(cx, |menu, cx| menu.open_at(Some(position), window, cx));
                });
                cx.stop_propagation();
            })
    }

    /// Line comments grouped by thread, each with Reply, or the reply box
    /// when it is open.
    pub(super) fn render_threads(
        view: &Entity<Self>,
        comments: &[&LineComment],
        theme: &UiTheme,
        cx: &App,
    ) -> Vec<AnyElement> {
        let this = view.read(cx);
        let mut threads: Vec<&str> = Vec::new();
        for comment in comments {
            if !threads.contains(&comment.thread.as_str()) {
                threads.push(&comment.thread);
            }
        }
        let can_resolve = this.can_resolve_threads();
        let can_reply = this.can_reply_to_threads();
        let mut out = Vec::new();
        for thread in threads {
            let in_thread: Vec<&&LineComment> =
                comments.iter().filter(|c| c.thread == thread).collect();
            let resolved = in_thread.first().is_some_and(|c| c.resolved);
            let expanded = !resolved || this.expanded_threads.contains(thread);
            let resolving = this.resolving.as_deref() == Some(thread);
            let c = &theme.colors;
            // Where a thread just jumped to starts, for the pane to be
            // put right on it.
            out.extend(this.thread_marker(view, thread));
            if resolved {
                let toggle = view.clone();
                let id = thread.to_owned();
                out.push(
                    div()
                        .id(SharedString::from(format!("hosted.thread.{thread}")))
                        .debug_selector({
                            let thread = thread.to_owned();
                            move || format!("hosted.thread.{thread}")
                        })
                        .mx(px(10.))
                        .my(px(4.))
                        .px(px(10.))
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.background)
                        .font_family(theme.fonts.body.clone())
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            toggle.update(cx, |this, cx| this.toggle_thread_expanded(&id, cx));
                        })
                        .child(
                            lucide(LucideIcon::CircleCheck)
                                .size(px(14.))
                                .text_color(c.success),
                        )
                        .child(div().flex_1().child(format!(
                            "Resolved · {} by {}",
                            match in_thread.len() {
                                1 => "1 comment".to_owned(),
                                n => format!("{n} comments"),
                            },
                            in_thread[0].comment.author.name()
                        )))
                        .child(if expanded { "Hide" } else { "Show" })
                        .into_any_element(),
                );
            }
            if !expanded {
                continue;
            }
            for comment in &in_thread {
                let number = this.selected.unwrap_or_default();
                let state = CommentState::of(this, number, &comment.comment.id);
                let extras = LineCardExtras {
                    focused: this.focused_thread() == Some(thread),
                    actions: (state.idle() && this.can_edit_line_comment(comment)).then(|| {
                        Self::comment_actions(
                            view,
                            &format!("hosted.line-comment.{}", comment.comment.id),
                            &comment.comment.id,
                            cx,
                        )
                    }),
                    editor: state
                        .editing
                        .as_ref()
                        .map(|editor| Self::comment_editor(view, editor, state.saving, cx)),
                    confirm: state
                        .confirming
                        .then(|| Self::delete_confirm(view, state.saving)),
                };
                out.push(line_comment_card(comment, theme, extras).into_any_element());
            }
            let open = this.reply_thread.as_ref().is_some_and(|(_, t)| t == thread);
            // Nothing to offer under the thread: no reply, no resolving
            // and no suggestion to apply.
            let apply_here =
                in_thread.iter().any(|c| suggested_change(c).is_some()) && this.on_pull_branch(cx);
            if !open && !can_reply && !can_resolve && !apply_here {
                continue;
            }
            if open {
                if let Some(composer) = Self::render_line_composer(view, theme, cx) {
                    out.push(composer.into_any_element());
                }
            } else {
                let reply = view.clone();
                let resolve = view.clone();
                let id = thread.to_owned();
                let resolve_id = thread.to_owned();
                // The latest suggested change in the thread, when the pull
                // request's branch is the one checked out here.
                let apply = in_thread
                    .iter()
                    .rev()
                    .find_map(|c| suggested_change(c))
                    .filter(|_| this.on_pull_branch(cx));
                let apply_view = view.clone();
                out.push(
                    div()
                        .flex()
                        .gap(px(4.))
                        .px(px(10.))
                        .pb(px(6.))
                        .font_family(theme.fonts.body.clone())
                        .when(can_reply, |row| {
                            row.child(
                                Button::new(SharedString::from(format!("hosted.reply.{thread}")))
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Sm)
                                    .label("Reply")
                                    .on_click(move |_, _, cx| {
                                        let id = id.clone();
                                        reply.update(cx, |this, cx| {
                                            this.set_reply_thread(Some(id), cx);
                                        });
                                    }),
                            )
                        })
                        .when(can_resolve, |row| {
                            row.child(
                                Button::new(SharedString::from(format!("hosted.resolve.{thread}")))
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Sm)
                                    .label(match (resolved, resolving) {
                                        (_, true) => "Saving…",
                                        (true, false) => "Unresolve",
                                        (false, false) => "Resolve",
                                    })
                                    .disabled(resolving)
                                    .on_click(move |_, _, cx| {
                                        resolve.update(cx, |this, cx| {
                                            this.toggle_thread_resolved(&resolve_id, cx);
                                        });
                                    }),
                            )
                        })
                        .when_some(apply, |row, change| {
                            row.child(
                                Button::new(SharedString::from(format!(
                                    "hosted.apply-suggestion.{thread}"
                                )))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Apply Suggestion")
                                .on_click(move |_, _, cx| {
                                    let change = change.clone();
                                    apply_view.update(cx, |this, cx| {
                                        this.apply_suggestion(change, cx);
                                    });
                                }),
                            )
                        })
                        .into_any_element(),
                );
            }
        }
        out
    }

    pub(super) fn render_line_composer(
        view: &Entity<Self>,
        theme: &UiTheme,
        cx: &App,
    ) -> Option<impl IntoElement> {
        let this = view.read(cx);
        let composer = this.line_composer.clone()?;
        let empty = composer.read(cx).value().trim().is_empty();
        let posting = this.posting_line.is_some();
        let replying = this.reply_thread.is_some();
        let c = &theme.colors;
        let cancel = view.clone();
        let send = view.clone();
        let hold = view.clone();
        let suggest = view.clone();
        let can_suggest = !replying && this.can_suggest() && this.target_lines_text().is_some();
        // Which lines a comment on several is for.
        let range = this
            .line_target
            .as_ref()
            .filter(|(_, t)| !replying && t.start.is_some())
            .map(|(_, t)| format!("Comment on {}", target_lines_text(t)));
        Some(
            div()
                .px(px(10.))
                .py(px(6.))
                .font_family(theme.fonts.body.clone())
                .whitespace_normal()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .p(px(8.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.background)
                        .when_some(range, |this, range| {
                            this.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(
                                        lucide(LucideIcon::Rows3)
                                            .size(px(13.))
                                            .text_color(c.muted_foreground),
                                    )
                                    .child(range),
                            )
                        })
                        .child(Textarea::new(&composer).aria_label("Line comment"))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .when(can_suggest, |row| {
                                    row.child(
                                        Button::new("hosted.line-comment.suggest")
                                            .variant(ButtonVariant::Ghost)
                                            .size(ButtonSize::Sm)
                                            .child(
                                                lucide(LucideIcon::FilePenLine)
                                                    .size(px(14.))
                                                    .text_color(c.muted_foreground),
                                            )
                                            .label("Suggest")
                                            .on_click(move |_, window, cx| {
                                                suggest.update(cx, |this, cx| {
                                                    this.insert_suggestion(window, cx);
                                                });
                                            }),
                                    )
                                    .child(div().flex_1())
                                })
                                .child(
                                    Button::new("hosted.line-comment.cancel")
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Sm)
                                        .label("Cancel")
                                        .on_click(move |_, _, cx| {
                                            cancel.update(cx, |this, cx| {
                                                this.set_line_target(None, cx);
                                            });
                                        }),
                                )
                                .when(!replying, |row| {
                                    row.child(
                                        Button::new("hosted.line-comment.draft")
                                            .variant(ButtonVariant::Outline)
                                            .size(ButtonSize::Sm)
                                            .label("Add to Review")
                                            .disabled(empty || posting)
                                            .on_click(move |_, window, cx| {
                                                hold.update(cx, |this, cx| {
                                                    this.add_to_review(window, cx);
                                                });
                                            }),
                                    )
                                })
                                .child(
                                    Button::new("hosted.line-comment.send")
                                        .size(ButtonSize::Sm)
                                        .label(match (posting, replying) {
                                            (true, _) => "Sending…",
                                            (false, true) => "Reply",
                                            (false, false) => "Comment Now",
                                        })
                                        .disabled(empty || posting)
                                        .on_click(move |_, window, cx| {
                                            send.update(cx, |this, cx| {
                                                if replying {
                                                    this.send_reply(window, cx);
                                                } else {
                                                    this.send_line_comment(window, cx);
                                                }
                                            });
                                        }),
                                ),
                        ),
                ),
        )
    }
}

/// One line comment, under its line or after the file's diff.
/// What a line comment card shows beyond the comment: Edit and Delete on
/// the account's own, its editor while it is edited, and the question
/// before it is deleted.
struct LineCardExtras {
    /// It is in the thread last jumped to.
    focused: bool,
    actions: Option<AnyElement>,
    editor: Option<AnyElement>,
    confirm: Option<AnyElement>,
}

fn line_comment_card(
    comment: &LineComment,
    theme: &UiTheme,
    extras: LineCardExtras,
) -> impl IntoElement {
    let c = &theme.colors;
    let LineCardExtras {
        focused,
        actions,
        editor,
        confirm,
    } = extras;
    let confirming = confirm.is_some();
    let line = comment_lines_text(comment);
    let (thread, id) = (comment.thread.clone(), comment.comment.id.clone());
    div()
        .debug_selector(move || format!("hosted.line-comment.{thread}.{id}"))
        .px(px(10.))
        .py(px(6.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(10.))
                .rounded(px(6.))
                .border_1()
                .border_color(if confirming {
                    c.destructive
                } else if focused {
                    c.primary
                } else {
                    c.border
                })
                .bg(c.background)
                .font_family(theme.fonts.body.clone())
                .whitespace_normal()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .child(
                            div()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child(comment.comment.author.name().to_owned()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_color(c.muted_foreground)
                                .child(format!("{} · {line}", when(&comment.comment.created_at))),
                        )
                        .children(actions),
                )
                .map(
                    |card| match (editor, split_suggestion(&comment.comment.body)) {
                        (Some(editor), _) => card.child(editor),
                        (None, None) => {
                            card.child(div().text_sm().child(comment.comment.body.clone()))
                        }
                        (None, Some((before, code, after))) => card
                            .when(!before.is_empty(), |card| {
                                card.child(div().text_sm().child(before))
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(c.border)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .px(px(8.))
                                            .py(px(4.))
                                            .bg(c.muted)
                                            .text_xs()
                                            .text_color(c.muted_foreground)
                                            .child("Suggested change"),
                                    )
                                    .child(
                                        div()
                                            .px(px(8.))
                                            .py(px(6.))
                                            .bg(gpui_kit::Hsla::from(c.success).opacity(0.12))
                                            .code_font(&theme.fonts.mono)
                                            .text_sm()
                                            .whitespace_nowrap()
                                            .flex()
                                            .flex_col()
                                            .children(code.lines().map(|l| {
                                                div().child(if l.is_empty() {
                                                    " ".to_owned()
                                                } else {
                                                    l.to_owned()
                                                })
                                            }))
                                            .when(code.is_empty(), |box_| {
                                                box_.text_color(c.muted_foreground)
                                                    .child("Remove these lines")
                                            }),
                                    ),
                            )
                            .when(!after.is_empty(), |card| {
                                card.child(div().text_sm().child(after))
                            }),
                    },
                )
                .children(confirm),
        )
}
