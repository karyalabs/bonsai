//! Reviewing a pull request: line comments held as drafts, the review bar,
//! and submitting a review with its verdict.

use bonsai_providers::{DraftComment, Verdict};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::account_provider,
    pending_comments::HeldComment,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
    },
};

use super::{
    Availability, HostedView, fresh,
    lines::{draft_note, target_lines_text},
};

impl HostedView {
    /// The review sent from here on a pull request, if any.
    #[must_use]
    pub fn reviewed(&self, number: u64) -> Option<Verdict> {
        self.reviewed.get(&number).copied()
    }

    /// Whether the host can ask for changes, asked without reading the
    /// account's token, since it is shown on every frame.
    pub(super) fn can_request_changes(&self) -> bool {
        match &self.availability {
            Availability::Ready(target) => {
                account_provider(&target.connected.account, self.env.client.clone())
                    .can_request_changes()
            }
            _ => false,
        }
    }

    /// Approves the selected pull request, or asks for changes, with the
    /// conversation's composer's text as the review's message and the
    /// line comments held back for it.
    pub fn review(&mut self, verdict: Verdict, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.clone() else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        self.submit_review(Some(verdict), body, ReviewBox::Conversation, window, cx);
    }

    /// The review's summary, written over the files.
    #[must_use]
    pub fn review_summary(&self) -> Option<&Entity<TextareaState>> {
        self.review_summary.as_ref()
    }

    /// Sends a review from the bar over the files: its summary and the
    /// line comments held back, with `verdict`, or as a comment with
    /// none. What is half-written under the conversation stays there.
    pub fn review_from_files(
        &mut self,
        verdict: Option<Verdict>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(summary) = self.review_summary.clone() else {
            return;
        };
        let body = summary.read(cx).value().trim().to_owned();
        self.submit_review(verdict, body, ReviewBox::Files, window, cx);
    }

    /// Holds the line composer's text back to send with a review, instead
    /// of sending it now.
    pub fn add_to_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((number, target)), Some(composer)) =
            (self.line_target.clone(), self.line_composer.clone())
        else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if body.is_empty() {
            return;
        }
        self.hold_draft(number, DraftComment { target, body }, cx);
        self.line_target = None;
        self.line_selection = None;
        composer.update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// Takes a held-back line comment out of the review.
    pub fn remove_draft(&mut self, number: u64, index: usize, cx: &mut Context<Self>) {
        if let Some(drafts) = self.drafts.get_mut(&number)
            && index < drafts.len()
        {
            drafts.remove(index);
            if drafts.is_empty() {
                self.drafts.remove(&number);
            }
            // The places of the ones after it changed.
            self.moving_draft = None;
            self.keep_unsent_now(number, cx);
            cx.notify();
        }
    }

    /// Drops every line comment held back for pull request `number`.
    pub fn discard_drafts(&mut self, number: u64, cx: &mut Context<Self>) {
        self.drafts.remove(&number);
        self.moving_draft = None;
        self.keep_unsent_now(number, cx);
        cx.notify();
    }

    /// Puts the words of a held-back line comment on the clipboard, to
    /// write them again elsewhere.
    pub fn copy_draft(&self, number: u64, index: usize, cx: &mut Context<Self>) {
        if let Some(held) = self.drafts(number).get(index) {
            cx.write_to_clipboard(ClipboardItem::new_string(held.draft.body.clone()));
        }
    }

    /// Has the next line picked in the selected pull request's diff
    /// take held-back line comment `index`, or with `None` leaves it
    /// where it is.
    pub fn move_draft(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        self.moving_draft = self
            .selected
            .zip(index)
            .filter(|(number, index)| *index < self.drafts(*number).len());
        if self.moving_draft.is_some() {
            self.line_target = None;
            self.line_selection = None;
            self.reply_thread = None;
        }
        cx.notify();
    }

    /// The held-back line comment the next line picked takes, by its
    /// place among pull request `number`'s.
    #[must_use]
    pub fn moving_draft(&self, number: u64) -> Option<usize> {
        self.moving_draft
            .filter(|(moving, _)| *moving == number)
            .map(|(_, index)| index)
    }

    /// Sends a review of the selected pull request: the held-back line
    /// comments, and `body` with `verdict`, or as a comment when there
    /// is none. `from` is the box `body` was written in, emptied once
    /// it is sent. Before, the body was always the conversation's
    /// composer's, also from Files, where that box doesn't show.
    pub fn submit_review(
        &mut self,
        verdict: Option<Verdict>,
        body: String,
        from: ReviewBox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if item.pull.is_none() || !item.state.is_open() || self.reviewing.is_some() {
            return;
        }
        let number = item.number;
        let body = body.trim().to_owned();
        // Ones written on an older commit stay behind: their lines may hold
        // something else now.
        let sent: Vec<HeldComment> = self
            .drafts(number)
            .iter()
            .filter(|d| !self.is_stale_draft(number, d))
            .cloned()
            .collect();
        let drafts: Vec<DraftComment> = sent.iter().map(|d| d.draft.clone()).collect();
        // Why nothing is sent is said: before, the button did nothing.
        let refused = if verdict == Some(Verdict::RequestChanges) && body.is_empty() {
            Some("Say what to change: Request Changes needs a message.")
        } else if verdict.is_none() && drafts.is_empty() && body.is_empty() {
            Some(if self.drafts(number).is_empty() {
                "Nothing to send yet. Write a summary, or add a comment to a line."
            } else {
                "The line comments in your review were written on an older commit, so they weren't sent. Move them to a line, or remove them."
            })
        } else {
            None
        };
        if let Some(why) = refused {
            self.action_error = Some((number, why.into()));
            cx.notify();
            return;
        }
        let known = item.pull.as_ref().and_then(|p| p.head_sha.clone());
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        self.reviewing = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            // A pull request listed without its head commit (a search's
            // answer, say) is asked for it first. Before, Approve did
            // nothing at all on one.
            let sha = match known {
                Some(sha) => Some(sha),
                None => provider
                    .pull_request(&api, &target.full_name, number)
                    .await
                    .ok()
                    .and_then(|pull| super::Item::from(pull).pull?.head_sha),
            };
            let result = match &sha {
                Some(sha) => Some(
                    provider
                        .submit_review(
                            &api,
                            &target.full_name,
                            number,
                            sha,
                            verdict,
                            &body,
                            &drafts,
                        )
                        .await,
                ),
                None => None,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.reviewing = None;
                match result {
                    None => this.action_error = Some((number, NO_HEAD.into())),
                    Some(Ok(())) => {
                        if let Some(verdict) = verdict {
                            this.reviewed.insert(number, verdict);
                        }
                        // The reviewers' row says where your review
                        // stands now, as the merge box does.
                        this.changed_here(number, cx);
                        this.drop_sent(number, &sent, cx);
                        if !body.is_empty() {
                            // The review's message joins the conversation.
                            this.invalidate(number, fresh::Part::Conversation);
                            match from {
                                ReviewBox::Conversation => this.clear_sent(number, window, cx),
                                ReviewBox::Files => this.clear_summary(number, window, cx),
                            }
                        }
                    }
                    // Sent in parts, and stopped part-way: the comments
                    // that went leave the review, so sending the rest
                    // doesn't post them a second time.
                    Some(Err(bonsai_providers::Error::PartlySent { sent: count, error })) => {
                        let gone = &sent[..count.min(sent.len())];
                        this.drop_sent(number, gone, cx);
                        this.action_error = Some((
                            number,
                            partly_sent_note(gone.len(), sent.len(), &error.to_string()).into(),
                        ));
                    }
                    Some(Err(error)) => {
                        this.action_error = Some((number, error.to_string().into()));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Empties the review summary just sent for pull request `number`.
    fn clear_summary(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.summary_for == Some(number) {
            if let Some(summary) = self.review_summary.clone() {
                summary.update(cx, |input, cx| input.set_value("", window, cx));
            }
        } else {
            self.summaries.remove(&number);
        }
    }

    /// Takes the line comments `sent` out of the review held back for
    /// pull request `number`, and reads its line comments again, now with
    /// these. Only the ones sent go: one added meanwhile stays, whatever
    /// the head is by now.
    fn drop_sent(&mut self, number: u64, sent: &[HeldComment], cx: &mut Context<Self>) {
        if sent.is_empty() {
            return;
        }
        if let Some(held) = self.drafts.get_mut(&number) {
            drop_held(held, sent);
            if held.is_empty() {
                self.drafts.remove(&number);
            }
        }
        self.keep_unsent_now(number, cx);
        self.invalidate(number, fresh::Part::Threads);
        self.invalidate(number, fresh::Part::Review);
        self.load_files(cx);
    }

    /// The line comments held back for a review on one line of a diff.
    pub(super) fn render_drafts(
        view: &Entity<Self>,
        number: u64,
        path: &str,
        (old, new): (Option<u32>, Option<u32>),
        theme: &UiTheme,
        cx: &App,
    ) -> Vec<AnyElement> {
        let c = &theme.colors;
        let this = view.read(cx);
        this.drafts(number)
            .iter()
            .enumerate()
            .filter(|(_, d)| {
                let target = &d.draft.target;
                target.path == path && target.old_line == old && target.new_line == new
            })
            .map(|(index, held)| {
                let stale = this.is_stale_draft(number, held);
                let draft = &held.draft;
                let remove = view.clone();
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .font_family(theme.fonts.body.clone())
                    .whitespace_normal()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(gpui_kit::Hsla::from(c.warning).opacity(0.6))
                            .bg(c.background)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_xs()
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .rounded(px(4.))
                                            .bg(gpui_kit::Hsla::from(c.warning).opacity(0.15))
                                            .text_color(c.warning)
                                            .child(if stale { "Older commit" } else { "Pending" }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_color(c.muted_foreground)
                                            .child(draft_note(&draft.target, stale)),
                                    )
                                    .child(
                                        Button::new(("hosted.draft.remove", index))
                                            .variant(ButtonVariant::Ghost)
                                            .size(ButtonSize::IconSm)
                                            .aria_label("Remove from review")
                                            .child(
                                                lucide(LucideIcon::X)
                                                    .size(px(13.))
                                                    .text_color(c.muted_foreground),
                                            )
                                            .on_click(move |_, _, cx| {
                                                remove.update(cx, |this, cx| {
                                                    this.remove_draft(number, index, cx);
                                                });
                                            }),
                                    ),
                            )
                            .child(div().text_sm().child(draft.body.clone())),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// The review being written, over the files of an open pull
    /// request: how many line comments wait in it, its summary, and
    /// Comment, Approve and Request Changes. Before, it showed only
    /// once a line comment waited, and only to send or drop those:
    /// approving meant going back to the end of the conversation.
    pub(super) fn render_review_bar(
        view: &Entity<Self>,
        number: u64,
        theme: &UiTheme,
        cx: &App,
    ) -> Option<AnyElement> {
        let this = view.read(cx);
        let held = this.drafts(number);
        let reviewable = this
            .item(number)
            .is_some_and(|item| item.pull.is_some() && item.state.is_open());
        if held.is_empty() && !reviewable {
            return None;
        }
        let count = this.current_drafts(number).len();
        let stale: Vec<(usize, HeldComment)> = held
            .iter()
            .enumerate()
            .filter(|(_, d)| this.is_stale_draft(number, d))
            .map(|(i, d)| (i, d.clone()))
            .collect();
        let c = &theme.colors;
        let reviewing = this.reviewing == Some(number);
        let moving = this.moving_draft(number);
        let discard = view.clone();
        let summary = match (count, stale.len()) {
            (0, 0) => {
                "No line comments in your review yet. Pick a line below to add one.".to_owned()
            }
            (0, 1) => "1 comment written on an older commit".to_owned(),
            (0, n) => format!("{n} comments written on an older commit"),
            (1, _) => "1 comment waits in your review".to_owned(),
            (n, _) => format!("{n} comments wait in your review"),
        };
        let tint = if held.is_empty() { c.border } else { c.warning };
        let bar = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                lucide(LucideIcon::MessageSquareMore)
                    .size(px(14.))
                    .text_color(if held.is_empty() {
                        c.muted_foreground
                    } else {
                        c.warning
                    }),
            )
            .child(
                div()
                    .debug_selector(|| "hosted.review.pending".into())
                    .flex_1()
                    .text_sm()
                    .child(summary),
            )
            .when(!held.is_empty(), |bar| {
                bar.child(
                    Button::new("hosted.review.discard")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .label("Discard")
                        .disabled(reviewing)
                        .on_click(move |_, _, cx| {
                            discard.update(cx, |this, cx| this.discard_drafts(number, cx));
                        }),
                )
            });
        // The summary and the three ways to send it.
        let send = this
            .review_summary
            .clone()
            .filter(|_| reviewable && this.summary_for == Some(number))
            .map(|field| {
                let empty = field.read(cx).value().trim().is_empty();
                let (comment, approve, request) = (view.clone(), view.clone(), view.clone());
                let reviewed = this.reviewed(number).map(|verdict| match verdict {
                    Verdict::Approve => "You approved this pull request.",
                    Verdict::RequestChanges => "You asked for changes.",
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(Textarea::new(&field).aria_label("Review summary"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .children(reviewed),
                            )
                            .when(this.can_request_changes(), |row| {
                                row.child(
                                    Button::new("hosted.review.request-changes")
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Sm)
                                        .label("Request Changes")
                                        .disabled(empty || reviewing)
                                        .on_click(move |_, window, cx| {
                                            request.update(cx, |this, cx| {
                                                this.review_from_files(
                                                    Some(Verdict::RequestChanges),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                            })
                            .child(
                                Button::new("hosted.review.approve")
                                    .variant(ButtonVariant::Outline)
                                    .size(ButtonSize::Sm)
                                    .child(
                                        lucide(LucideIcon::Check)
                                            .size(px(14.))
                                            .text_color(c.success),
                                    )
                                    .label("Approve")
                                    .disabled(reviewing)
                                    .on_click(move |_, window, cx| {
                                        approve.update(cx, |this, cx| {
                                            this.review_from_files(
                                                Some(Verdict::Approve),
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .child(
                                Button::new("hosted.review.submit")
                                    .size(ButtonSize::Sm)
                                    .label(if reviewing { "Sending…" } else { "Comment" })
                                    .disabled(reviewing || (empty && count == 0))
                                    .on_click(move |_, window, cx| {
                                        comment.update(cx, |this, cx| {
                                            this.review_from_files(None, window, cx);
                                        });
                                    }),
                            ),
                    )
            });
        // A comment being moved waits for a line.
        let moving_note = moving.map(|_| {
            let cancel = view.clone();
            div()
                .debug_selector(|| "hosted.review.moving".into())
                .flex()
                .items_center()
                .gap(px(6.))
                .pl(px(22.))
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .child("Pick the line below that this comment belongs on."),
                )
                .child(
                    Button::new("hosted.review.move.cancel")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .label("Cancel")
                        .on_click(move |_, _, cx| {
                            cancel.update(cx, |this, cx| this.move_draft(None, cx));
                        }),
                )
        });
        // Their lines may be gone from the diff, so they're listed here too,
        // to read, copy, move to a line of the diff as it is, or remove.
        let older = (!stale.is_empty()).then(|| {
            div()
                .debug_selector(|| "hosted.review.stale".into())
                .flex()
                .flex_col()
                .gap(px(4.))
                .pl(px(22.))
                .child(div().text_xs().text_color(c.muted_foreground).child(
                    "Written on an older commit, so not sent: their lines changed. \
                     Move each to the line it belongs on now, or remove it.",
                ))
                .children(stale.into_iter().map(|(index, held)| {
                    let (remove, copy, relocate) = (view.clone(), view.clone(), view.clone());
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .when(moving == Some(index), |row| {
                            row.rounded(px(4.))
                                .bg(gpui_kit::Hsla::from(c.primary).opacity(0.12))
                        })
                        .child(
                            div()
                                .flex_none()
                                .text_color(c.muted_foreground)
                                .child(format!(
                                    "{} {}",
                                    held.draft.target.path,
                                    target_lines_text(&held.draft.target)
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(held.draft.body.lines().next().unwrap_or("").to_owned()),
                        )
                        .child(
                            Button::new(("hosted.review.stale.copy", index))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Copy Text")
                                .on_click(move |_, _, cx| {
                                    copy.update(cx, |this, cx| {
                                        this.copy_draft(number, index, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new(("hosted.review.stale.move", index))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Move to…")
                                .disabled(reviewing)
                                .on_click(move |_, _, cx| {
                                    relocate.update(cx, |this, cx| {
                                        this.move_draft(Some(index), cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new(("hosted.review.stale.remove", index))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::IconSm)
                                .aria_label("Remove from review")
                                .disabled(reviewing)
                                .child(
                                    lucide(LucideIcon::X)
                                        .size(px(13.))
                                        .text_color(c.muted_foreground),
                                )
                                .on_click(move |_, _, cx| {
                                    remove.update(cx, |this, cx| {
                                        this.remove_draft(number, index, cx);
                                    });
                                }),
                        )
                }))
        });
        Some(
            div()
                .debug_selector(|| "hosted.review.bar".into())
                .flex()
                .flex_col()
                .gap(px(6.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(gpui_kit::Hsla::from(tint).opacity(0.6))
                .when(!held.is_empty(), |bar| {
                    bar.bg(gpui_kit::Hsla::from(c.warning).opacity(0.08))
                })
                .child(bar)
                .children(send)
                .children(moving_note)
                .children(older)
                .into_any_element(),
        )
    }
}

/// Which box a review's message was written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewBox {
    /// The composer under the conversation.
    Conversation,
    /// The summary over the files.
    Files,
}

/// What says that nothing was sent to a pull request whose head commit
/// the host doesn't say.
pub(super) const NO_HEAD: &str =
    "This pull request's head commit isn't known, so nothing was sent. Reload and try again.";

/// Takes each of `sent` out of `held`, once: two comments alike on one
/// line are two comments.
fn drop_held(held: &mut Vec<HeldComment>, sent: &[HeldComment]) {
    for sent in sent {
        if let Some(at) = held.iter().position(|d| d == sent) {
            held.remove(at);
        }
    }
}

/// What to say when a review sent in parts stopped with `error` after
/// `sent` of its `of` line comments had gone.
fn partly_sent_note(sent: usize, of: usize, error: &str) -> String {
    let left = of.saturating_sub(sent);
    match (sent, left) {
        (0, _) => error.to_owned(),
        (1, 0) => format!("Your line comment was sent, but the review wasn't: {error}"),
        (n, 0) => format!("Your {n} line comments were sent, but the review wasn't: {error}"),
        (n, 1) => format!(
            "{n} of {of} line comments {} sent. The other waits in your review: {error}",
            if n == 1 { "was" } else { "were" }
        ),
        (n, left) => format!(
            "{n} of {of} line comments {} sent. The other {left} wait in your review: {error}",
            if n == 1 { "was" } else { "were" }
        ),
    }
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{DraftComment, LineTarget};

    use super::*;

    fn held(line: u32, body: &str) -> HeldComment {
        HeldComment {
            draft: DraftComment {
                target: LineTarget {
                    path: "src/sync.rs".into(),
                    old_path: None,
                    old_line: None,
                    new_line: Some(line),
                    start: None,
                },
                body: body.into(),
            },
            head: Some("abc7".into()),
            mark: None,
            line: None,
        }
    }

    #[test]
    fn a_review_stopped_part_way_keeps_only_what_was_not_sent() {
        let sent = vec![held(3, "Name this"), held(7, "Why?"), held(9, "And this")];
        // One written while the review was being sent stays too.
        let mut review = sent.clone();
        review.push(held(12, "Later"));
        drop_held(&mut review, &sent[..1]);
        assert_eq!(
            review,
            [held(7, "Why?"), held(9, "And this"), held(12, "Later")]
        );
        // Two alike are two: one sent takes one out.
        let mut twins = vec![held(3, "Same"), held(3, "Same")];
        drop_held(&mut twins, &[held(3, "Same")]);
        assert_eq!(twins, [held(3, "Same")]);
    }

    #[test]
    fn says_how_far_a_review_sent_in_parts_got() {
        let why = "Line 7 is not in the diff.";
        assert_eq!(
            partly_sent_note(1, 3, why),
            "1 of 3 line comments was sent. The other 2 wait in your review: Line 7 is not in the diff."
        );
        assert_eq!(
            partly_sent_note(2, 3, why),
            "2 of 3 line comments were sent. The other waits in your review: Line 7 is not in the diff."
        );
        assert_eq!(
            partly_sent_note(2, 2, "You already approved this pull request."),
            "Your 2 line comments were sent, but the review wasn't: You already approved this pull request."
        );
        assert_eq!(partly_sent_note(0, 2, why), why);
    }
}
