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
                        if !drafts.is_empty() {
                            // Only the ones sent go: one added meanwhile
                            // stays, whatever the head is by now.
                            if let Some(held) = this.drafts.get_mut(&number) {
                                for sent in &sent {
                                    if let Some(at) = held.iter().position(|d| d == sent) {
                                        held.remove(at);
                                    }
                                }
                                if held.is_empty() {
                                    this.drafts.remove(&number);
                                }
                            }
                            this.keep_unsent_now(number, cx);
                            // Read the line comments again, now with these.
                            this.invalidate(number, fresh::Part::Review);
                            this.load_files(cx);
                        }
                        if !body.is_empty() {
                            // The review's message joins the conversation.
                            this.invalidate(number, fresh::Part::Conversation);
                            this.clear_sent(number, window, cx);
                        }
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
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
