//! Reviewing a pull request: line comments held as drafts, the review bar,
//! and submitting a review with its verdict.

use bonsai_providers::{DraftComment, Verdict};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    accounts::account_provider,
    pending_comments::HeldComment,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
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
    /// composer's text as the review's message and the line comments held
    /// back for it.
    pub fn review(&mut self, verdict: Verdict, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_review(Some(verdict), window, cx);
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
            self.keep_unsent_now(number, cx);
            cx.notify();
        }
    }

    /// Drops every line comment held back for pull request `number`.
    pub fn discard_drafts(&mut self, number: u64, cx: &mut Context<Self>) {
        self.drafts.remove(&number);
        self.keep_unsent_now(number, cx);
        cx.notify();
    }

    /// Sends a review of the selected pull request: the held-back line
    /// comments, and the composer's text with `verdict`, or as a comment
    /// when there is none.
    pub fn submit_review(
        &mut self,
        verdict: Option<Verdict>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let Some(composer) = self.composer.clone() else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if item.pull.is_none() || !item.state.is_open() || self.reviewing.is_some() {
            return;
        }
        let number = item.number;
        // Ones written on an older commit stay behind: their lines may hold
        // something else now.
        let sent: Vec<HeldComment> = self
            .drafts(number)
            .iter()
            .filter(|d| !self.is_stale_draft(number, d))
            .cloned()
            .collect();
        let drafts: Vec<DraftComment> = sent.iter().map(|d| d.draft.clone()).collect();
        if verdict == Some(Verdict::RequestChanges) && body.is_empty() {
            return;
        }
        if verdict.is_none() && drafts.is_empty() && body.is_empty() {
            return;
        }
        let Some(sha) = item.pull.as_ref().and_then(|p| p.head_sha.clone()) else {
            return;
        };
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
            let result = provider
                .submit_review(
                    &api,
                    &target.full_name,
                    number,
                    &sha,
                    verdict,
                    &body,
                    &drafts,
                )
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reviewing = None;
                match result {
                    Ok(()) => {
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
                            this.clear_sent(number, window, cx);
                        }
                    }
                    // Sent in parts, and stopped part-way: the comments
                    // that went leave the review, so sending the rest
                    // doesn't post them a second time.
                    Err(bonsai_providers::Error::PartlySent { sent: count, error }) => {
                        let gone = &sent[..count.min(sent.len())];
                        this.drop_sent(number, gone, cx);
                        this.action_error = Some((
                            number,
                            partly_sent_note(gone.len(), sent.len(), &error.to_string()).into(),
                        ));
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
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

    /// The review being written: how many line comments wait in it, and
    /// buttons to send them or drop them.
    pub(super) fn render_review_bar(
        view: &Entity<Self>,
        number: u64,
        theme: &UiTheme,
        cx: &App,
    ) -> Option<AnyElement> {
        let this = view.read(cx);
        let held = this.drafts(number);
        if held.is_empty() {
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
        let discard = view.clone();
        let submit = view.clone();
        let summary = match (count, stale.len()) {
            (0, 1) => "1 comment written on an older commit".to_owned(),
            (0, n) => format!("{n} comments written on an older commit"),
            (1, _) => "1 comment waits in your review".to_owned(),
            (n, _) => format!("{n} comments wait in your review"),
        };
        let bar = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                lucide(LucideIcon::MessageSquareMore)
                    .size(px(14.))
                    .text_color(c.warning),
            )
            .child(div().flex_1().text_sm().child(summary))
            .child(
                Button::new("hosted.review.discard")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .label("Discard")
                    .disabled(reviewing)
                    .on_click(move |_, _, cx| {
                        discard.update(cx, |this, cx| this.discard_drafts(number, cx));
                    }),
            )
            .when(count > 0, |bar| {
                bar.child(
                    Button::new("hosted.review.submit")
                        .size(ButtonSize::Sm)
                        .label(if reviewing {
                            "Sending…"
                        } else {
                            "Send Comments"
                        })
                        .disabled(reviewing)
                        .on_click(move |_, window, cx| {
                            submit.update(cx, |this, cx| this.submit_review(None, window, cx));
                        }),
                )
            });
        // Their lines may be gone from the diff, so they're listed here too,
        // to read and remove.
        let older = (!stale.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .pl(px(22.))
                .child(div().text_xs().text_color(c.muted_foreground).child(
                    "Written on an older commit, so not sent: the lines may have changed. \
                     Write them again on the current lines, or remove them.",
                ))
                .children(stale.into_iter().map(|(index, held)| {
                    let remove = view.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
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
                .flex()
                .flex_col()
                .gap(px(6.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(gpui_kit::Hsla::from(c.warning).opacity(0.6))
                .bg(gpui_kit::Hsla::from(c.warning).opacity(0.08))
                .child(bar)
                .children(older)
                .into_any_element(),
        )
    }
}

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
