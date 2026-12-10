//! An item's conversation: its comments and timeline events, editing,
//! deleting and reacting to comments, and drawing them.

use bonsai_providers::{
    Comment, EventKind, ItemState, LineComment, Person, REACTIONS, Reaction, TimelineEvent,
    reaction_emoji,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, Window, div, px,
};

use crate::ui::{
    button::{Button, ButtonSize, ButtonVariant},
    tag::Tag,
    textarea::{Textarea, TextareaState},
    theme::UiTheme,
};

use super::{
    Candidates, DetailSection, HostedEvent, HostedView, Item, closing_issues, display::when, fresh,
    parse_time,
};

/// Where one comment is in being edited or deleted.
pub(super) struct CommentState {
    pub(super) editing: Option<Entity<TextareaState>>,
    pub(super) confirming: bool,
    pub(super) saving: bool,
}

impl CommentState {
    pub(super) fn of(view: &HostedView, number: u64, id: &str) -> Self {
        Self {
            editing: view
                .comment_edit
                .as_ref()
                .filter(|(n, edited, _)| *n == number && edited == id)
                .map(|(_, _, editor)| editor.clone()),
            confirming: view.confirming_delete_comment() == Some(id),
            saving: view.saving_comment.as_deref() == Some(id),
        }
    }

    /// Neither being edited nor waiting for its deletion to be confirmed.
    pub(super) fn idle(&self) -> bool {
        self.editing.is_none() && !self.confirming
    }
}

/// Counts one more (or one fewer) `content` reaction, keeping them in
/// [`REACTIONS`] order and dropping one nobody has left.
pub fn count_reaction(reactions: &mut Vec<Reaction>, content: &str, added: bool) {
    if let Some(i) = reactions.iter().position(|r| r.content == content) {
        if added {
            reactions[i].count += 1;
        } else if reactions[i].count <= 1 {
            reactions.remove(i);
        } else {
            reactions[i].count -= 1;
        }
    } else if added {
        let rank = |c: &str| {
            REACTIONS
                .iter()
                .position(|r| *r == c)
                .unwrap_or(REACTIONS.len())
        };
        let at = reactions
            .iter()
            .position(|r| rank(&r.content) > rank(content))
            .unwrap_or(reactions.len());
        reactions.insert(
            at,
            Reaction {
                content: content.to_owned(),
                count: 1,
            },
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conversation {
    Loading,
    Loaded(Vec<Comment>),
    Failed(SharedString),
}

impl HostedView {
    /// The selected item's comments, if they have been asked for.
    #[must_use]
    pub fn conversation(&self, number: u64) -> Option<&Conversation> {
        self.conversations.get(&number)
    }

    /// Why item `number`'s conversation is as it was last read, when
    /// reading it again failed.
    #[must_use]
    pub fn conversation_stale(&self, number: u64) -> Option<&str> {
        self.conversation_retries
            .stale(number)
            .filter(|_| matches!(self.conversation(number), Some(Conversation::Loaded(_))))
    }

    /// Loads the selected item's comments the first time it is shown, and
    /// again by itself after a read that failed.
    pub fn load_conversation(&mut self, cx: &mut Context<Self>) {
        self.complete_selected(cx);
        self.load_merge_preview(cx);
        self.load_checks(cx);
        self.load_readiness(cx);
        // Where the host lists them at the same place, the line
        // comments come with the conversation's read: they aren't read
        // by themselves, below.
        let with_threads = self.claim_threads(cx);
        self.load_files(cx);
        self.load_commits(cx);
        self.load_assignee_names(cx);
        self.load_reviewer_states(cx);
        self.load_events(cx);
        let Some(number) = self.selected else {
            return;
        };
        let Some(item) = self.selected() else {
            return;
        };
        let stamp = self.stamp(item);
        if !self.conversation_wanted(number, &stamp, cx) {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.conversations
                    .insert(number, Conversation::Failed(error));
                return;
            }
        };
        self.reading(number, fresh::Part::Conversation, stamp.clone());
        // The conversation shown stays until the new one is in.
        if !matches!(
            self.conversations.get(&number),
            Some(Conversation::Loaded(_))
        ) {
            self.conversations.insert(number, Conversation::Loading);
        }
        let kind = self.item_kind();
        let edits = self.edits;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let repo = target.full_name.as_str();
            let both = with_threads
                .then(|| provider.comments_with_line_comments(&api, repo, number))
                .flatten();
            // The line comments read with it, or why they weren't.
            let (result, threads) = match both {
                Some(read) => match read.await {
                    Ok((comments, threads)) => (Ok(comments), Some(Ok(threads))),
                    Err(error) => {
                        let why = error.to_string();
                        (Err(error), Some(Err(why)))
                    }
                },
                None => (provider.comments(&api, repo, kind, number).await, None),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(threads) = threads {
                    this.threads_came(number, &stamp, edits, threads, cx);
                }
                if !this.is_fresh(number, fresh::Part::Conversation, &stamp) {
                    return;
                }
                if this.edits != edits {
                    // Asked before a comment was sent or changed here, so
                    // it may lack it: read again.
                    this.invalidate(number, fresh::Part::Conversation);
                    cx.notify();
                    return;
                }
                let comments = match result {
                    Ok(comments) => comments,
                    Err(error) => {
                        // Read again by itself when that may work, as
                        // the list, the checks and the line comments
                        // are. Before, a conversation that failed to
                        // load stayed failed until Reload.
                        this.part_failed(
                            |this| &mut this.conversation_retries,
                            number,
                            &error,
                            |this, number, cx| {
                                this.invalidate(number, fresh::Part::Conversation);
                                this.load_conversation(cx);
                            },
                            cx,
                        );
                        // The comments shown stay, under a line saying
                        // they weren't updated and why.
                        if !matches!(
                            this.conversations.get(&number),
                            Some(Conversation::Loaded(_))
                        ) {
                            this.conversations
                                .insert(number, Conversation::Failed(error.to_string().into()));
                        }
                        cx.notify();
                        return;
                    }
                };
                this.conversation_retries.succeeded(number);
                this.conversations
                    .insert(number, Conversation::Loaded(comments));
                cx.notify();
            });
        }));
    }

    /// Whether item `number`'s conversation is to be read for `stamp`
    /// now: it wasn't yet, or the wait after a read that failed ended
    /// while another item showed.
    fn conversation_wanted(
        &mut self,
        number: u64,
        stamp: &fresh::Stamp,
        cx: &mut Context<Self>,
    ) -> bool {
        let now = cx.background_executor().now();
        if self.conversation_retries.take_due(number, now) {
            self.invalidate(number, fresh::Part::Conversation);
        }
        !(self.conversations.contains_key(&number)
            && self.is_fresh(number, fresh::Part::Conversation, stamp))
    }

    /// Whether the selected pull request's line comments come with the
    /// read of its conversation that is about to be made, and marks
    /// them as being read if so. They do on a host that lists both at
    /// one place (Bitbucket, Azure DevOps), when they are wanted too.
    /// Before, that place was read once for each, whenever a pull
    /// request opened or was read again.
    fn claim_threads(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = self.selected() else {
            return false;
        };
        if item.pull.is_none()
            || !matches!(
                self.section,
                DetailSection::Conversation | DetailSection::Files
            )
        {
            return false;
        }
        let number = item.number;
        let stamp = self.stamp(item);
        if !self.conversation_wanted(number, &stamp, cx) {
            return false;
        }
        let Ok((target, api, provider)) = self.session() else {
            return false;
        };
        if provider
            .comments_with_line_comments(&api, &target.full_name, number)
            .is_none()
        {
            return false;
        }
        let now = cx.background_executor().now();
        if self.thread_retries.take_due(number, now) {
            self.invalidate(number, fresh::Part::Threads);
        }
        // Not read for this yet, or last failed with the conversation
        // and waiting for this read of it.
        if self.is_fresh(number, fresh::Part::Threads, &stamp)
            && !self.threads_follow.contains(&number)
        {
            return false;
        }
        self.reading(number, fresh::Part::Threads, stamp);
        true
    }

    /// Pull request `number`'s line comments came with its
    /// conversation's read for `stamp`, or failed with it for the reason
    /// given. One that failed is read again with the conversation, when
    /// that is: it has no wait of its own, or the place both are listed
    /// at would be asked twice each time.
    fn threads_came(
        &mut self,
        number: u64,
        stamp: &fresh::Stamp,
        edits: u64,
        threads: Result<Vec<LineComment>, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_fresh(number, fresh::Part::Threads, stamp) {
            return;
        }
        if self.edits != edits {
            // Asked before a line comment was sent or changed here.
            self.threads_follow.remove(&number);
            self.invalidate(number, fresh::Part::Threads);
            cx.notify();
            return;
        }
        match threads {
            Ok(threads) => {
                self.threads_follow.remove(&number);
                self.set_line_comments(number, threads);
                self.thread_retries.succeeded(number);
            }
            Err(why) => {
                self.threads_follow.insert(number);
                self.thread_retries.failed_with(number, why.into());
            }
        }
        cx.notify();
    }

    /// The selected item's events besides comments, once read.
    #[must_use]
    pub fn events(&self, number: u64) -> &[TimelineEvent] {
        self.events
            .get(&number)
            .and_then(|(_, events)| events.as_deref())
            .unwrap_or_default()
    }

    /// Reads the selected item's events the first time it is shown, and
    /// again once the host says it changed.
    fn load_events(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        let rereads = self
            .events_rereads
            .get(&number)
            .copied()
            .unwrap_or_default();
        let stamp = format!("{} {} {rereads}", item.updated_at, self.freshness);
        if self
            .events
            .get(&number)
            .is_some_and(|(read, _)| *read == stamp)
        {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        let kind = self.item_kind();
        let kept = self.events.remove(&number).and_then(|(_, events)| events);
        self.events.insert(number, (stamp.clone(), kept));
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.events(&api, &target.full_name, kind, number).await;
            let _ = this.update(cx, |this, cx| {
                let Some((read, events)) = this.events.get_mut(&number) else {
                    return;
                };
                if *read != stamp {
                    return;
                }
                // What was shown stays should the read fail, and it is
                // read again with the list's next read, or once something
                // is done to the item here. Before, the timeline went
                // empty. (Read again as it next drew, a host that kept
                // failing was asked with every frame.)
                if let Ok(read_now) = result {
                    *events = Some(read_now);
                    cx.notify();
                }
            });
        }));
    }

    /// Whether `comment` is this account's own and can be edited and
    /// deleted from here.
    #[must_use]
    pub fn can_edit_comment(&self, comment: &Comment) -> bool {
        !comment.id.is_empty()
            && self
                .me()
                .is_some_and(|me| comment.author.username.eq_ignore_ascii_case(me))
            && self
                .session()
                .is_ok_and(|(_, _, provider)| provider.can_edit_comments())
    }

    /// Whether reactions can be left on `comment` from here.
    #[must_use]
    pub fn can_react(&self, comment: &Comment) -> bool {
        !comment.id.is_empty()
            && self.me().is_some()
            && self
                .session()
                .is_ok_and(|(_, _, provider)| provider.can_react())
    }

    /// Opens or closes the reaction picker on the comment with `id`.
    pub fn pick_reaction(&mut self, id: &str, cx: &mut Context<Self>) {
        self.picking_reaction = if self.picking_reaction.as_deref() == Some(id) {
            None
        } else {
            Some(id.to_owned())
        };
        cx.notify();
    }

    /// Leaves `content` on the selected item's comment with `id`, or takes
    /// it back if it is already yours.
    pub fn toggle_reaction(&mut self, id: &str, content: &str, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        if self.reacting.is_some() {
            return;
        }
        let Some(me) = self.me().map(str::to_owned) else {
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
        let kind = self.item_kind();
        let id = id.to_owned();
        let content = content.to_owned();
        self.reacting = Some(id.clone());
        self.picking_reaction = None;
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .toggle_reaction(&api, &target.full_name, kind, number, &id, &content, &me)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.reacting = None;
                match result {
                    Ok(added) => {
                        let key = (id.clone(), content.clone());
                        if added {
                            this.my_reactions.insert(key);
                        } else {
                            this.my_reactions.remove(&key);
                        }
                        this.edits += 1;
                        if let Some(Conversation::Loaded(comments)) =
                            this.conversations.get_mut(&number)
                            && let Some(comment) = comments.iter_mut().find(|c| c.id == id)
                        {
                            count_reaction(&mut comment.reactions, &content, added);
                        }
                    }
                    Err(error) => {
                        this.action_error =
                            Some((number, format!("Couldn't react: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Whether `content` on the comment with `id` was left from here.
    #[must_use]
    pub fn reacted(&self, id: &str, content: &str) -> bool {
        self.my_reactions
            .contains(&(id.to_owned(), content.to_owned()))
    }

    /// The comment being edited, and its editor.
    #[must_use]
    pub fn comment_edit(&self) -> Option<(&str, &Entity<TextareaState>)> {
        self.comment_edit
            .as_ref()
            .map(|(_, id, editor)| (id.as_str(), editor))
    }

    /// The comment with `id` on item `number`, and whether it is a line
    /// comment rather than one in the conversation.
    fn find_comment(&self, number: u64, id: &str) -> Option<(&Comment, bool)> {
        if let Some(Conversation::Loaded(comments)) = self.conversations.get(&number)
            && let Some(comment) = comments.iter().find(|c| c.id == id)
        {
            return Some((comment, false));
        }
        self.line_comments(number)
            .iter()
            .find(|c| c.comment.id == id)
            .map(|c| (&c.comment, true))
    }

    /// Opens the comment with `id` on the selected item, in its
    /// conversation or on its lines, for editing.
    pub fn edit_comment(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        let Some((comment, _)) = self.find_comment(number, id) else {
            return;
        };
        let body = comment.body.clone();
        let editor = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).rows(4);
            input.set_value(body, window, cx);
            input
        });
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        editor.update(cx, |input, cx| input.focus(window, cx));
        self.comment_edit = Some((number, id.to_owned(), editor));
        self.confirm_delete_comment = None;
        cx.notify();
    }

    pub fn cancel_comment_edit(&mut self, cx: &mut Context<Self>) {
        self.comment_edit = None;
        cx.notify();
    }

    /// Saves the edited comment's new text.
    pub fn save_comment_edit(&mut self, cx: &mut Context<Self>) {
        let Some((number, id, editor)) = self.comment_edit.clone() else {
            return;
        };
        let body = editor.read(cx).value().trim().to_owned();
        if body.is_empty() || self.saving_comment.is_some() {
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
        let line = self.find_comment(number, &id).is_some_and(|(_, line)| line);
        self.saving_comment = Some(id.clone());
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = if line {
                provider
                    .edit_line_comment(&api, &target.full_name, number, &id, &body)
                    .await
            } else {
                provider
                    .edit_comment(&api, &target.full_name, kind, number, &id, &body)
                    .await
            };
            let _ = this.update(cx, |this, cx| {
                this.saving_comment = None;
                match result {
                    Ok(()) => {
                        this.edits += 1;
                        if let Some(Conversation::Loaded(comments)) =
                            this.conversations.get_mut(&number)
                            && let Some(comment) = comments.iter_mut().find(|c| c.id == id)
                        {
                            comment.body.clone_from(&body);
                        }
                        if line
                            && let Some(comment) = this
                                .line_comments_mut(number)
                                .iter_mut()
                                .find(|c| c.comment.id == id)
                        {
                            comment.comment.body = body;
                        }
                        this.comment_edit = None;
                    }
                    Err(error) => {
                        this.action_error =
                            Some((number, format!("Couldn't save the comment: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Asks to confirm deleting the comment with `id`, or stops asking with
    /// `None`.
    pub fn confirm_delete_comment(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        self.confirm_delete_comment = id.zip(self.selected).map(|(id, n)| (n, id.to_owned()));
        cx.notify();
    }

    /// The comment waiting for its deletion to be confirmed.
    #[must_use]
    pub fn confirming_delete_comment(&self) -> Option<&str> {
        self.confirm_delete_comment
            .as_ref()
            .map(|(_, id)| id.as_str())
    }

    /// Deletes the comment whose deletion was confirmed.
    pub fn delete_comment(&mut self, cx: &mut Context<Self>) {
        let Some((number, id)) = self.confirm_delete_comment.clone() else {
            return;
        };
        if self.saving_comment.is_some() {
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
        let line = self.find_comment(number, &id).is_some_and(|(_, line)| line);
        self.saving_comment = Some(id.clone());
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = if line {
                provider
                    .delete_line_comment(&api, &target.full_name, number, &id)
                    .await
            } else {
                provider
                    .delete_comment(&api, &target.full_name, kind, number, &id)
                    .await
            };
            let _ = this.update(cx, |this, cx| {
                this.saving_comment = None;
                this.confirm_delete_comment = None;
                match result {
                    Ok(()) if line => {
                        this.edits += 1;
                        this.line_comments_mut(number)
                            .retain(|c| c.comment.id != id);
                    }
                    Ok(()) => {
                        this.edits += 1;
                        if let Some(Conversation::Loaded(comments)) =
                            this.conversations.get_mut(&number)
                        {
                            comments.retain(|c| c.id != id);
                        }
                        if let Some(item) = this.item_mut(number) {
                            item.comments = item.comments.map(|n| n.saturating_sub(1));
                        }
                    }
                    Err(error) => {
                        this.action_error = Some((
                            number,
                            format!("Couldn't delete the comment: {error}").into(),
                        ));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The display name of `username`, when the host gave one for them
    /// anywhere Bonsai has read: the people who can be assigned, authors
    /// and commenters. Azure DevOps names people by email address, which
    /// reads badly beside the names it gives authors.
    pub(super) fn display_name(&self, username: &str) -> Option<String> {
        let same = |p: &&Person| p.username.eq_ignore_ascii_case(username);
        let candidates = match &self.candidates {
            Some(Candidates::Loaded(people)) => people.as_slice(),
            _ => &[],
        };
        let commenters = self.conversations.values().flat_map(|c| match c {
            Conversation::Loaded(comments) => comments.as_slice(),
            _ => &[],
        });
        candidates
            .iter()
            .chain(self.items.iter().map(|i| &i.author))
            .chain(commenters.map(|c| &c.author))
            .find(same)
            .and_then(|p| p.display_name.clone())
            .filter(|name| !name.is_empty())
    }

    /// A person's chip: their name, with the username or email in its
    /// tooltip when the two differ.
    pub(super) fn person_tag(&self, id: (&'static str, usize), username: &str) -> AnyElement {
        match self.display_name(username) {
            Some(name) => {
                let tip = SharedString::from(username.to_owned());
                div()
                    .id(id)
                    .child(Tag::new(id, name))
                    .tooltip(move |_, cx| crate::ui::tooltip::text_tooltip(tip.clone(), cx))
                    .into_any_element()
            }
            None => Tag::new(id, username.to_owned()).into_any_element(),
        }
    }

    /// One event in an item's conversation, as a line between comments.
    pub(super) fn render_event(event: &TimelineEvent, cx: &App) -> AnyElement {
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let icon = match &event.kind {
            EventKind::Labeled(_) | EventKind::Unlabeled(_) => LucideIcon::Tag,
            EventKind::Assigned(_) => LucideIcon::UserPlus,
            EventKind::Unassigned(_) => LucideIcon::UserMinus,
            EventKind::ReviewRequested(_) => LucideIcon::Eye,
            EventKind::Approved => LucideIcon::Check,
            EventKind::ChangesRequested => LucideIcon::FileDiff,
            EventKind::Milestoned(_) | EventKind::Demilestoned(_) => LucideIcon::Milestone,
            EventKind::Renamed { .. } => LucideIcon::Pencil,
            EventKind::Closed => LucideIcon::CircleX,
            EventKind::Reopened => LucideIcon::CircleDot,
            EventKind::Merged => LucideIcon::GitMerge,
            EventKind::ForcePushed => LucideIcon::GitCommitHorizontal,
            EventKind::BranchDeleted => LucideIcon::Trash,
            EventKind::Locked => LucideIcon::Lock,
            EventKind::Unlocked => LucideIcon::LockOpen,
        };
        let actor = if event.actor.is_empty() {
            "Someone".to_owned()
        } else {
            event.actor.clone()
        };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .text_xs()
            .text_color(c.muted_foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .size(px(22.))
                    .rounded_full()
                    .bg(c.muted)
                    .child(lucide(icon).size(px(12.)).text_color(c.muted_foreground)),
            )
            .child(
                div().flex_1().min_w_0().child(
                    gpui_kit::StyledText::new(format!(
                        "{actor} {} · {}",
                        event.describe(),
                        when(&event.created_at)
                    ))
                    .with_highlights([(
                        0..actor.len(),
                        gpui_kit::HighlightStyle {
                            color: Some(c.foreground.into()),
                            font_weight: Some(gpui_kit::FontWeight::MEDIUM),
                            ..Default::default()
                        },
                    )]),
                ),
            )
            .into_any_element()
    }

    /// One comment in an item's conversation, with Edit and Delete on the
    /// account's own.
    pub(super) fn render_comment(
        view: &Entity<Self>,
        this: &Self,
        number: u64,
        index: usize,
        comment: &Comment,
        cx: &App,
    ) -> AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let state = CommentState::of(this, number, &comment.id);
        let own = state.idle() && this.can_edit_comment(comment);
        let mut header = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(comment.author.name().to_owned()),
            )
            .child(
                div()
                    .flex_1()
                    .text_color(c.muted_foreground)
                    .child(when(&comment.created_at)),
            );
        if own {
            header = header.child(Self::comment_actions(
                view,
                &format!("hosted.comment.{index}"),
                &comment.id,
                cx,
            ));
        }
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(12.))
            .rounded(px(8.))
            .border_1()
            .border_color(if state.confirming {
                c.destructive
            } else {
                c.border
            })
            .child(header);
        if let Some(editor) = &state.editing {
            card = card.child(Self::comment_editor(view, editor, state.saving, cx));
        } else {
            card = card.child(Self::rich_text(
                view,
                // By the host's id, so what the text keeps (a selection)
                // stays with its comment as others come and go above.
                SharedString::from(if comment.id.is_empty() {
                    format!("hosted.comment.{number}.{index}")
                } else {
                    format!("hosted.comment.{number}.id.{}", comment.id)
                }),
                &comment.body,
                cx,
            ));
        }
        if let Some(reactions) = Self::render_reactions(view, this, index, comment, cx) {
            card = card.child(reactions);
        }
        if state.confirming {
            card = card.child(Self::delete_confirm(view, state.saving));
        }
        card.into_any_element()
    }

    /// Edit and Delete buttons for one of the account's own comments.
    pub(super) fn comment_actions(
        view: &Entity<Self>,
        key: &str,
        id: &str,
        cx: &App,
    ) -> AnyElement {
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let on_edit = view.clone();
        let on_delete = view.clone();
        let edit_id = id.to_owned();
        let delete_id = id.to_owned();
        div()
            .flex()
            .items_center()
            .child(
                Button::new(SharedString::from(format!("{key}.edit")))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .aria_label("Edit comment")
                    .child(
                        lucide(LucideIcon::Pencil)
                            .size(px(13.))
                            .text_color(c.muted_foreground),
                    )
                    .on_click(move |_, window, cx| {
                        on_edit.update(cx, |this, cx| this.edit_comment(&edit_id, window, cx));
                    }),
            )
            .child(
                Button::new(SharedString::from(format!("{key}.delete")))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .aria_label("Delete comment")
                    .child(
                        lucide(LucideIcon::Trash)
                            .size(px(13.))
                            .text_color(c.muted_foreground),
                    )
                    .on_click(move |_, _, cx| {
                        on_delete.update(cx, |this, cx| {
                            this.confirm_delete_comment(Some(&delete_id), cx);
                        });
                    }),
            )
            .into_any_element()
    }

    /// The editor for a comment being edited, with Cancel and Save.
    pub(super) fn comment_editor(
        view: &Entity<Self>,
        editor: &Entity<TextareaState>,
        saving: bool,
        cx: &App,
    ) -> AnyElement {
        let on_save = view.clone();
        let on_cancel = view.clone();
        let empty = editor.read(cx).value().trim().is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(Textarea::new(editor).aria_label("Edit comment"))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("hosted.comment.cancel")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label("Cancel")
                            .disabled(saving)
                            .on_click(move |_, _, cx| {
                                on_cancel.update(cx, Self::cancel_comment_edit);
                            }),
                    )
                    .child(
                        Button::new("hosted.comment.save")
                            .size(ButtonSize::Sm)
                            .label(if saving { "Saving…" } else { "Save" })
                            .disabled(saving || empty)
                            .on_click(move |_, _, cx| {
                                on_save.update(cx, Self::save_comment_edit);
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Asks to confirm deleting a comment.
    pub(super) fn delete_confirm(view: &Entity<Self>, saving: bool) -> AnyElement {
        let on_delete = view.clone();
        let on_keep = view.clone();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .pt(px(4.))
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .child("Delete this comment? This can't be undone."),
            )
            .child(
                Button::new("hosted.comment.keep")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label("Keep")
                    .disabled(saving)
                    .on_click(move |_, _, cx| {
                        on_keep.update(cx, |this, cx| this.confirm_delete_comment(None, cx));
                    }),
            )
            .child(
                Button::new("hosted.comment.delete-confirm")
                    .variant(ButtonVariant::Destructive)
                    .size(ButtonSize::Sm)
                    .label(if saving { "Deleting…" } else { "Delete" })
                    .disabled(saving)
                    .on_click(move |_, _, cx| on_delete.update(cx, Self::delete_comment)),
            )
            .into_any_element()
    }

    /// A comment's reactions, each a button that leaves or takes back that
    /// reaction, and a picker for a new one.
    fn render_reactions(
        view: &Entity<Self>,
        this: &Self,
        index: usize,
        comment: &Comment,
        cx: &App,
    ) -> Option<AnyElement> {
        let can_react = this.can_react(comment);
        if comment.reactions.is_empty() && !can_react {
            return None;
        }
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let busy = this.reacting.as_deref() == Some(comment.id.as_str());
        let mut row = div().flex().flex_wrap().items_center().gap(px(6.));
        for reaction in &comment.reactions {
            let mine = this.reacted(&comment.id, &reaction.content);
            let on_click = view.clone();
            let id = comment.id.clone();
            let content = reaction.content.clone();
            row = row.child(
                Button::new(SharedString::from(format!(
                    "hosted.reaction.{index}.{}",
                    reaction.content
                )))
                .variant(if mine {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Outline
                })
                .size(ButtonSize::Xs)
                .aria_label(format!("{} {}", reaction.content, reaction.count))
                .disabled(!can_react || busy)
                .child(format!(
                    "{} {}",
                    reaction_emoji(&reaction.content),
                    reaction.count
                ))
                .on_click(move |_, _, cx| {
                    on_click.update(cx, |this, cx| this.toggle_reaction(&id, &content, cx));
                }),
            );
        }
        if can_react {
            let on_pick = view.clone();
            let id = comment.id.clone();
            row = row.child(
                Button::new(("hosted.reaction.add", index))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .aria_label("Add reaction")
                    .disabled(busy)
                    .child(
                        lucide(LucideIcon::FaceSlightlySmilingPlus)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    )
                    .on_click(move |_, _, cx| {
                        on_pick.update(cx, |this, cx| this.pick_reaction(&id, cx));
                    }),
            );
        }
        let picking = can_react && this.picking_reaction.as_deref() == Some(comment.id.as_str());
        let picker = picking.then(|| {
            let mut picker = div()
                .flex()
                .flex_wrap()
                .gap(px(2.))
                .p(px(4.))
                .rounded(px(8.))
                .border_1()
                .border_color(c.border)
                .bg(c.popover);
            for content in REACTIONS {
                let on_click = view.clone();
                let id = comment.id.clone();
                picker = picker.child(
                    Button::new(SharedString::from(format!(
                        "hosted.reaction.pick.{index}.{content}"
                    )))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .aria_label(content)
                    .child(reaction_emoji(content))
                    .on_click(move |_, _, cx| {
                        on_click.update(cx, |this, cx| this.toggle_reaction(&id, content, cx));
                    }),
                );
            }
            div().flex().child(picker)
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(row)
                .children(picker)
                .into_any_element(),
        )
    }

    /// The issues a pull request's description says it closes, each a
    /// button that shows it in Issues.
    pub(super) fn render_closes(
        view: &Entity<Self>,
        this: &Self,
        item: &Item,
        cx: &App,
    ) -> Option<AnyElement> {
        item.pull.as_ref()?;
        let full_name = this.target()?.full_name.clone();
        let issues = closing_issues(&item.body, &full_name);
        if issues.is_empty() {
            return None;
        }
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let closes = if item.state == ItemState::Merged {
            "Closed"
        } else {
            "Closes"
        };
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .child(div().text_color(c.muted_foreground).child(closes));
        for number in issues {
            let open = view.clone();
            row = row.child(
                Button::new(("hosted.closes", number))
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .child(
                        lucide(LucideIcon::CircleDot)
                            .size(px(12.))
                            .text_color(c.success),
                    )
                    .label(format!("#{number}"))
                    .aria_label(format!("Show issue {number}"))
                    .on_click(move |_, _, cx| {
                        open.update(cx, |_, cx| cx.emit(HostedEvent::ShowIssue(number)));
                    }),
            );
        }
        Some(row.into_any_element())
    }
}

/// Where one entry of an item's conversation is: a comment's index in
/// its comments, or an event's in its events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryAt {
    Comment(usize),
    Event(usize),
    /// The thread on the diff's lines at this index of those given.
    Thread(usize),
}

/// Comments and events together, oldest first. Comments keep their index
/// for editing; at the same moment a comment comes first.
#[cfg(test)]
pub(crate) fn timeline_order(comments: &[Comment], events: &[TimelineEvent]) -> Vec<EntryAt> {
    timeline_order_with(comments, events, &[])
}

/// [`timeline_order`] with the threads on the diff's lines among them,
/// each where its first comment was written, at one of `threads`.
pub(crate) fn timeline_order_with(
    comments: &[Comment],
    events: &[TimelineEvent],
    threads: &[&str],
) -> Vec<EntryAt> {
    let mut entries: Vec<(&str, EntryAt)> = comments
        .iter()
        .enumerate()
        .map(|(i, c)| (c.created_at.as_str(), EntryAt::Comment(i)))
        .chain(
            events
                .iter()
                .enumerate()
                .map(|(i, e)| (e.created_at.as_str(), EntryAt::Event(i))),
        )
        .chain(
            threads
                .iter()
                .enumerate()
                .map(|(i, at)| (*at, EntryAt::Thread(i))),
        )
        .collect();
    // Hosts write times in different shapes, so compare moments; unreadable
    // ones go last. Each time is read once, not once a comparison.
    entries.sort_by_cached_key(|(time, _)| {
        let moment = parse_time(time);
        (moment.is_none(), moment)
    });
    entries.into_iter().map(|(_, entry)| entry).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_reactions_in_order() {
        let mut reactions = Vec::new();
        count_reaction(&mut reactions, "rocket", true);
        count_reaction(&mut reactions, "+1", true);
        count_reaction(&mut reactions, "+1", true);
        count_reaction(&mut reactions, "heart", true);
        let shown = |r: &[Reaction]| {
            r.iter()
                .map(|r| format!("{}{}", r.content, r.count))
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(&reactions), ["+12", "heart1", "rocket1"]);
        count_reaction(&mut reactions, "+1", false);
        count_reaction(&mut reactions, "heart", false);
        count_reaction(&mut reactions, "eyes", false);
        assert_eq!(shown(&reactions), ["+11", "rocket1"]);
    }
}
