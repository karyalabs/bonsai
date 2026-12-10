//! The keyboard in what is being written: ⌘Enter sends it, as the box's
//! main button does, and Escape closes an empty box under a diff's line.
//! Without this ⌘Enter reached the app's Commit command, which left the
//! page for Changes with the comment unsent, and committed what was
//! staged there when a summary was written.

use gpui_kit::{Context, Focusable as _, Keystroke, Window};

use super::HostedView;

/// What a key pressed in one of the view's boxes does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    /// ⌘Enter on a Mac, Ctrl+Enter elsewhere.
    Send,
    Escape,
}

/// The box of the view that has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focused {
    /// The new comment under the conversation.
    Comment,
    /// The box under a diff's line: a new line comment, or a reply.
    Line,
    /// The review's summary, over the files.
    Summary,
    /// A comment of the account's own being edited.
    CommentEdit,
    /// The title or description being edited.
    Edit,
    /// A box whose button isn't one to press by a key in passing (the
    /// merge's commit message, why a review is dismissed), or that has
    /// none: the list's search.
    Other,
}

impl HostedView {
    /// Watches the keys pressed in the view's boxes, from its first
    /// render on.
    pub(super) fn watch_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.keys.is_some() {
            return;
        }
        let weak = cx.entity().downgrade();
        let handle = window.window_handle();
        // Before the editor's own bindings and the app's commands.
        self.keys = Some(cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != handle {
                return;
            }
            let Some(key) = key_of(&event.keystroke, cx) else {
                return;
            };
            let Some(view) = weak.upgrade() else {
                return;
            };
            if view.update(cx, |this, cx| this.key_pressed(key, window, cx)) {
                cx.stop_propagation();
            }
        }));
    }

    /// The box of the view the keyboard is in, if it is in one.
    fn focused_box(&self, window: &Window, cx: &gpui_kit::App) -> Option<Focused> {
        let has = |handle: gpui_kit::FocusHandle| handle.is_focused(window);
        if self
            .composer
            .as_ref()
            .is_some_and(|c| has(c.focus_handle(cx)))
        {
            return Some(Focused::Comment);
        }
        if self
            .line_composer
            .as_ref()
            .is_some_and(|c| has(c.focus_handle(cx)))
        {
            return Some(Focused::Line);
        }
        if self
            .review_summary
            .as_ref()
            .is_some_and(|c| has(c.focus_handle(cx)))
        {
            return Some(Focused::Summary);
        }
        if self
            .comment_edit
            .as_ref()
            .is_some_and(|(.., editor)| has(editor.focus_handle(cx)))
        {
            return Some(Focused::CommentEdit);
        }
        if self
            .editing
            .as_ref()
            .is_some_and(|e| has(e.title.focus_handle(cx)) || has(e.body.focus_handle(cx)))
        {
            return Some(Focused::Edit);
        }
        let other = self
            .merge_message
            .as_ref()
            .is_some_and(|m| has(m.title.focus_handle(cx)) || has(m.body.focus_handle(cx)))
            || self
                .dismissing
                .as_ref()
                .is_some_and(|d| has(d.message.focus_handle(cx)))
            || self
                .editing
                .as_ref()
                .is_some_and(|e| has(e.new_label.focus_handle(cx)))
            || self
                .search
                .as_ref()
                .is_some_and(|s| has(s.focus_handle(cx)));
        other.then_some(Focused::Other)
    }

    /// Whether the keyboard is in one of the view's boxes.
    pub(crate) fn has_focus(&self, window: &Window, cx: &gpui_kit::App) -> bool {
        self.focused_box(window, cx).is_some()
    }

    /// Acts on `key` when the keyboard is in one of the view's boxes, and
    /// says whether the key was this view's: it goes no further then.
    fn key_pressed(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Left by the keyboard, it keeps the focus it had (GPUI leaves
        // it on a box that no longer draws): the keys are another
        // section's then. Before, ⌘Enter sent the comment from Changes.
        if !self.shown {
            return false;
        }
        let Some(focused) = self.focused_box(window, cx) else {
            return false;
        };
        match (key, focused) {
            (Key::Send, Focused::Comment) => self.comment(window, cx),
            (Key::Send, Focused::Line) => {
                if self.reply_thread.is_some() {
                    self.send_reply(window, cx);
                } else {
                    self.send_line_comment(window, cx);
                }
            }
            // As the bar's Comment does: the summary and the line
            // comments waiting, with no verdict.
            (Key::Send, Focused::Summary) => self.review_from_files(None, window, cx),
            (Key::Send, Focused::CommentEdit) => self.save_comment_edit(cx),
            (Key::Send, Focused::Edit) => self.save_edit(cx),
            // Nothing is sent, and nothing is committed either.
            (Key::Send, Focused::Other) => {}
            // An empty box closes; one with words in it stays, so a
            // stray Escape loses nothing.
            (Key::Escape, Focused::Line) => {
                let empty = self
                    .line_composer
                    .as_ref()
                    .is_some_and(|c| c.read(cx).value().trim().is_empty());
                if !empty {
                    return false;
                }
                if self.reply_thread.is_some() {
                    self.set_reply_thread(None, cx);
                } else {
                    self.set_line_target(None, cx);
                }
            }
            (Key::Escape, _) => return false,
        }
        true
    }
}

/// Which of the keys the view acts on `keystroke` is, if any.
fn key_of(keystroke: &Keystroke, cx: &gpui_kit::App) -> Option<Key> {
    let modifiers = keystroke.modifiers;
    match keystroke.key.as_str() {
        "enter" if modifiers.secondary(cx) && !modifiers.shift && !modifiers.alt => Some(Key::Send),
        "escape" if !modifiers.modified() => Some(Key::Escape),
        _ => None,
    }
}

/// The placeholder of a box ⌘Enter sends: what to write, and the key.
pub(super) fn placeholder(cx: &gpui_kit::App) -> String {
    placeholder_on(cx.platform_info().os)
}

fn placeholder_on(os: gpui_kit::OperatingSystem) -> String {
    format!(
        "Leave a comment (Markdown). {} sends it.",
        crate::ui::kbd::format_shortcut("secondary-enter", os)
    )
}

#[cfg(test)]
mod tests {
    use gpui_kit::OperatingSystem;

    use super::placeholder_on;

    #[test]
    fn the_placeholder_names_the_key_that_sends() {
        assert_eq!(
            placeholder_on(OperatingSystem::Mac),
            "Leave a comment (Markdown). ⌘↩ sends it."
        );
    }
}
