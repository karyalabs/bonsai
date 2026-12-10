//! Writing a comment: the composer and its suggestions, keeping what is
//! written but not sent, sending it, and saved replies.

use std::path::PathBuf;

use gpui_icons::LucideIcon;
use gpui_kit::{AppContext as _, Context, Entity, Window};

use crate::ui::{
    composer::{ComposerEvent, ComposerState, ComposerSuggestion},
    menu::MenuItem,
    textarea::TextareaState,
};

use super::{Candidates, Conversation, HostedView};

/// Replies kept for reuse in comments, on this Mac, beside the accounts
/// file, newest last.
#[derive(Debug, Default)]
pub(super) struct SavedReplies {
    pub(super) path: PathBuf,
    pub(super) replies: Vec<String>,
}

impl SavedReplies {
    pub(super) fn load(path: PathBuf) -> Self {
        let replies = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, replies }
    }

    pub(super) fn save(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(&self.replies) {
            let _ = std::fs::write(&self.path, json);
        }
    }
}

/// A saved reply's first line, shortened, for its menu entry.
fn reply_title(reply: &str) -> String {
    let first = reply
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if first.chars().count() > 48 {
        format!("{}…", first.chars().take(47).collect::<String>())
    } else {
        first.to_owned()
    }
}

pub(super) fn reply_items(
    replies: &[String],
    this: &gpui_kit::WeakEntity<HostedView>,
) -> Vec<MenuItem> {
    let mut items = vec![MenuItem::label("hosted.replies.heading", "Saved Replies")];
    if replies.is_empty() {
        items.push(MenuItem::label(
            "hosted.replies.none",
            "Write a reply, then save it here to use it again.",
        ));
    }
    for (index, reply) in replies.iter().enumerate() {
        let this = this.clone();
        let text = reply.clone();
        let mut item = MenuItem::new(("hosted.replies.use", index), reply_title(reply));
        if reply.lines().count() > 1 {
            item = item.description(format!("{} lines", reply.lines().count()));
        }
        items.push(item.on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| this.insert_saved_reply(&text, window, cx));
        }));
    }
    items.push(MenuItem::separator());
    let save = this.clone();
    items.push(
        MenuItem::new("hosted.replies.save", "Save This Reply")
            .icon(LucideIcon::BookmarkPlus)
            .on_click(move |_, _, cx| {
                let _ = save.update(cx, HostedView::save_reply);
            }),
    );
    if !replies.is_empty() {
        let remove: Vec<MenuItem> = replies
            .iter()
            .enumerate()
            .map(|(index, reply)| {
                let this = this.clone();
                MenuItem::new(("hosted.replies.remove", index), reply_title(reply)).on_click(
                    move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.remove_saved_reply(index, cx));
                    },
                )
            })
            .collect();
        items.push(MenuItem::submenu("hosted.replies.remove", "Remove", remove));
    }
    items
}

impl HostedView {
    /// The new comment's editor.
    #[must_use]
    pub fn composer(&self) -> Option<&Entity<TextareaState>> {
        self.composer.as_ref()
    }

    /// The new comment's box, with its suggestions.
    #[cfg(test)]
    pub(crate) fn comment_box(&self) -> Option<&Entity<ComposerState>> {
        self.comment_box.as_ref()
    }

    pub(super) fn ensure_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.is_none() {
            let comment_box = cx.new(|cx| {
                let mut state = ComposerState::new(12, window, cx);
                let placeholder = super::keys::placeholder(cx);
                state.set_placeholder(placeholder, window, cx);
                state.set_triggers(['@', '#'], cx);
                state.set_submit_on_enter(false);
                state
            });
            cx.subscribe(&comment_box, |this, comment_box, event, cx| match event {
                ComposerEvent::Autocomplete { trigger, query } => {
                    if *trigger == '@' {
                        this.mention_query = Some(query.clone());
                        // Offers who can be assigned too, once read: a
                        // read that failed is tried again as an `@` starts,
                        // not with every key after it.
                        if query.is_empty()
                            || !matches!(this.candidates, Some(Candidates::Failed(_)))
                        {
                            this.load_assignee_choices(cx);
                        }
                    } else {
                        this.mention_query = None;
                    }
                    let suggestions = this.suggestions(*trigger, query);
                    comment_box.update(cx, |state, cx| state.set_suggestions(suggestions, cx));
                }
                ComposerEvent::AutocompleteClosed | ComposerEvent::Accept { .. } => {
                    this.mention_query = None;
                }
                ComposerEvent::Change => cx.notify(),
                _ => {}
            })
            .detach();
            // A pasted image or file is attached, where the host takes them.
            let view = cx.entity().downgrade();
            comment_box.update(cx, |state, _| {
                state.set_on_paste(move |item, window, cx| {
                    let Some(view) = view.upgrade() else {
                        return false;
                    };
                    if !view.read(cx).can_attach() {
                        return false;
                    }
                    let Some(paths) = crate::attach::pasted_files(item) else {
                        return false;
                    };
                    view.update(cx, |this, cx| this.attach_files(paths, window, cx));
                    true
                });
            });
            let composer = comment_box.read(cx).input().clone();
            cx.observe(&composer, |this, _, cx| {
                // What's written is kept on this Mac once typing pauses.
                this.keep_unsent_soon(cx);
                cx.notify();
            })
            .detach();
            self.composer = Some(composer);
            self.comment_box = Some(comment_box);
        }
        if self.line_composer.is_none() {
            let composer = cx.new(|cx| {
                // Grows to show a suggested change on several lines.
                TextareaState::new(window, cx)
                    .auto_grow(2, 12)
                    .placeholder(super::keys::placeholder(cx))
            });
            cx.observe(&composer, |_, _, cx| cx.notify()).detach();
            self.line_composer = Some(composer);
        }
        if self.review_summary.is_none() {
            let summary = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(1, 8)
                    .placeholder("Review summary (optional for Approve and Comment)")
            });
            cx.observe(&summary, |_, _, cx| cx.notify()).detach();
            self.review_summary = Some(summary);
        }
    }

    /// Offers the people again for the `@` the comment's caret is in,
    /// after they were read.
    pub(super) fn refresh_mentions(&mut self, cx: &mut Context<Self>) {
        let (Some(query), Some(comment_box)) =
            (self.mention_query.clone(), self.comment_box.clone())
        else {
            return;
        };
        let suggestions = self.suggestions('@', &query);
        comment_box.update(cx, |state, cx| state.set_suggestions(suggestions, cx));
    }

    /// What the comment box offers after `@` (people) or `#` (pull
    /// requests and issues in the list), best matches first.
    #[must_use]
    pub fn suggestions(&self, trigger: char, query: &str) -> Vec<ComposerSuggestion> {
        const SHOWN: usize = 8;
        let query = query.to_lowercase();
        match trigger {
            '@' => {
                let mut people: Vec<(String, Option<String>)> = Vec::new();
                let mut add = |username: &str, name: Option<&str>| {
                    if !username.is_empty()
                        && !people.iter().any(|(u, _)| u.eq_ignore_ascii_case(username))
                    {
                        people.push((username.to_owned(), name.map(str::to_owned)));
                    }
                };
                // People in this conversation first, then anyone who can be
                // asked to review or be assigned, then other authors.
                if let Some(item) = self.selected() {
                    add(&item.author.username, item.author.display_name.as_deref());
                    if let Some(Conversation::Loaded(comments)) =
                        self.conversations.get(&item.number)
                    {
                        for comment in comments {
                            add(
                                &comment.author.username,
                                comment.author.display_name.as_deref(),
                            );
                        }
                    }
                }
                if let Some(Candidates::Loaded(candidates)) = &self.candidates {
                    for person in candidates {
                        add(&person.username, person.display_name.as_deref());
                    }
                }
                for item in &self.items {
                    add(&item.author.username, item.author.display_name.as_deref());
                }
                let mut matches: Vec<(bool, ComposerSuggestion)> = people
                    .into_iter()
                    .filter_map(|(username, name)| {
                        let login = username.to_lowercase();
                        let full = name.as_deref().unwrap_or_default().to_lowercase();
                        let starts = login.starts_with(&query) || full.starts_with(&query);
                        (starts || login.contains(&query) || full.contains(&query)).then(|| {
                            let suggestion = ComposerSuggestion::new(
                                format!("@{username}"),
                                name.clone().unwrap_or_else(|| username.clone()),
                            );
                            let suggestion = if name.is_some() {
                                suggestion.description(format!("@{username}"))
                            } else {
                                suggestion
                            };
                            (starts, suggestion.icon(LucideIcon::AtSign))
                        })
                    })
                    .collect();
                // Prefix matches first, keeping the order above otherwise.
                matches.sort_by_key(|(starts, _)| !starts);
                matches.into_iter().map(|(_, s)| s).take(SHOWN).collect()
            }
            '#' => self
                .items
                .iter()
                .filter(|item| {
                    query.is_empty()
                        || item.number.to_string().starts_with(&query)
                        || item.title.to_lowercase().contains(&query)
                })
                .take(SHOWN)
                .map(|item| {
                    ComposerSuggestion::new(format!("#{}", item.number), item.title.clone())
                        .description(format!("#{}", item.number))
                        .icon(if item.pull.is_some() {
                            LucideIcon::GitPullRequest
                        } else {
                            LucideIcon::CircleDot
                        })
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Puts the selected item's unsent comment in the composer, keeping
    /// the one it held for the item it was written for.
    pub(super) fn swap_unsent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer_for == self.selected {
            return;
        }
        let Some(composer) = self.composer.clone() else {
            return;
        };
        let text = composer.read(cx).value().to_string();
        let previous = self.composer_for;
        if let Some(previous) = previous {
            if text.trim().is_empty() {
                self.unsent.remove(&previous);
            } else {
                self.unsent.insert(previous, text);
            }
        }
        self.composer_for = None;
        if let Some(previous) = previous {
            // Kept now: the pause after typing no longer waits for it.
            self.keep_unsent_now(previous, cx);
        }
        let next = self
            .selected
            .and_then(|number| self.unsent.remove(&number))
            .unwrap_or_default();
        composer.update(cx, |input, cx| input.set_value(next, window, cx));
        self.composer_for = self.selected;
        self.swap_summary(window, cx);
    }

    /// Puts the selected pull request's review summary in its box over
    /// the files, keeping the one it held for the pull request it was
    /// written for, while this view lives.
    pub(super) fn swap_summary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Another repository's or account's is emptied even when no
        // pull request is selected yet, or one of the same number is.
        if self.summary_for == self.selected && !self.summary_dropped {
            return;
        }
        let Some(summary) = self.review_summary.clone() else {
            return;
        };
        self.summary_dropped = false;
        let text = summary.read(cx).value().to_string();
        if let Some(previous) = self.summary_for {
            if text.trim().is_empty() {
                self.summaries.remove(&previous);
            } else {
                self.summaries.insert(previous, text);
            }
        }
        let next = self
            .selected
            .and_then(|number| self.summaries.remove(&number))
            .unwrap_or_default();
        summary.update(cx, |input, cx| input.set_value(next, window, cx));
        self.summary_for = self.selected;
    }

    /// Empties the comment just sent on item `number`: the composer, or
    /// the item's unsent comment if another item was picked meanwhile.
    pub(super) fn clear_sent(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer_for == Some(number) {
            if let Some(composer) = self.composer.clone() {
                composer.update(cx, |input, cx| input.set_value("", window, cx));
            }
        } else {
            self.unsent.remove(&number);
        }
        self.keep_unsent_now(number, cx);
    }

    /// Whether item `number` has a comment written but not sent, other than
    /// the one being written now.
    #[must_use]
    pub fn has_unsent(&self, number: u64) -> bool {
        self.unsent.contains_key(&number)
    }

    /// Sends the composer's text as a comment on the selected item, and adds
    /// it to the conversation.
    pub fn comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(number), Some(composer)) = (self.selected, self.composer.clone()) else {
            return;
        };
        let body = composer.read(cx).value().trim().to_owned();
        if body.is_empty() || self.posting.is_some() || self.attaching(number) > 0 {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let kind = self.item_kind();
        self.posting = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = provider
                .add_comment(&api, &target.full_name, kind, number, &body)
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.posting = None;
                match result {
                    Ok(comment) => {
                        this.edits += 1;
                        if let Some(Conversation::Loaded(comments)) =
                            this.conversations.get_mut(&number)
                        {
                            comments.push(comment);
                        }
                        if let Some(item) = this.item_mut(number) {
                            item.comments = item.comments.map(|n| n + 1);
                        }
                        this.clear_sent(number, window, cx);
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The replies saved for reuse.
    #[must_use]
    pub fn saved_replies(&self) -> &[String] {
        &self.saved_replies.replies
    }

    fn update_replies_menu(&mut self, cx: &mut Context<Self>) {
        let items = reply_items(&self.saved_replies.replies, &cx.entity().downgrade());
        self.replies_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Saves the comment being written as a reply to reuse.
    pub fn save_reply(&mut self, cx: &mut Context<Self>) {
        let Some(composer) = &self.composer else {
            return;
        };
        let text = composer.read(cx).value().trim().to_owned();
        if text.is_empty() || self.saved_replies.replies.contains(&text) {
            return;
        }
        self.saved_replies.replies.push(text);
        self.saved_replies.save();
        self.update_replies_menu(cx);
        cx.notify();
    }

    /// Forgets the saved reply at `index`.
    pub fn remove_saved_reply(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.saved_replies.replies.len() {
            return;
        }
        self.saved_replies.replies.remove(index);
        self.saved_replies.save();
        self.update_replies_menu(cx);
        cx.notify();
    }

    /// Puts a saved reply into the comment being written, after what is
    /// there.
    pub fn insert_saved_reply(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.clone() else {
            return;
        };
        composer.update(cx, |input, cx| {
            let current = input.value().trim_end().to_owned();
            let next = if current.is_empty() {
                text.to_owned()
            } else {
                format!("{current}\n\n{text}")
            };
            input.set_value(next, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }
}
