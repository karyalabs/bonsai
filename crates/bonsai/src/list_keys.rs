//! The keyboard in a hosted screen's list (pull requests, issues, CI runs,
//! releases, the inbox): ↑ and ↓ move the selection, Home and End go to
//! the first and last row, as in History and Changes, and the row
//! selected is scrolled into view. The list takes the keyboard with a
//! click on a row, Tab, or the command that shows its screen.
//!
//! The keyboard goes to the pane the list is in, which draws whenever
//! its screen shows, not to the rows: they give way to "Reading…" or an
//! error, and GPUI drops the app's commands while the keyboard is on
//! something that isn't drawn. For the same reason the workspace takes
//! the keyboard back as a screen is left (`refocus_left_hosted`).

use std::time::Duration;

use gpui_kit::{
    App, Context, FocusHandle, InteractiveElement as _, KeyDownEvent, Keystroke, ScrollHandle,
    Stateful, StatefulInteractiveElement as _, Task, Window,
};

/// How long the selection must rest, moved by a key held down, before
/// what it selects is read from the host: a held ↓ runs through a row
/// every few hundredths of a second, and each pull request or CI run
/// shown costs several requests.
pub(crate) const SETTLE: Duration = Duration::from_millis(150);

/// Where a key moves a list's selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListMove {
    Up,
    Down,
    First,
    Last,
}

impl ListMove {
    /// What `keystroke` asks of a list, if anything: the plain keys only,
    /// so the app's commands keep theirs.
    pub(crate) fn of(keystroke: &Keystroke) -> Option<Self> {
        if keystroke.modifiers.modified() {
            return None;
        }
        match keystroke.key.as_str() {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "home" => Some(Self::First),
            "end" => Some(Self::Last),
            _ => None,
        }
    }

    /// The row to select in a list of `count`, from the one selected at
    /// `current`. With none selected ↓ starts at the top and ↑ at the
    /// bottom; at either end the selection stays.
    pub(crate) fn from(self, current: Option<usize>, count: usize) -> Option<usize> {
        let last = count.checked_sub(1)?;
        Some(match self {
            Self::Up => current.map_or(last, |at| at.saturating_sub(1)),
            Self::Down => current.map_or(0, |at| (at + 1).min(last)),
            Self::First => 0,
            Self::Last => last,
        })
    }
}

/// What a list that scrolls its own rows keeps to be moved through by
/// the keyboard.
#[derive(Default)]
pub(crate) struct ListKeys {
    /// Made as the list first draws.
    focus: std::cell::OnceCell<FocusHandle>,
    scroll: ScrollHandle,
    /// The wait before a selection moved by a held key is read.
    settle: Option<Task<()>>,
}

impl ListKeys {
    /// Gives the list the keyboard.
    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle(cx).focus(window, cx);
    }

    /// What takes the keyboard for the list: a stop for Tab.
    pub(crate) fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.focus
            .get_or_init(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    /// Scrolls just far enough that the list's child `at` shows: for the
    /// first, to the very top, with the space above it.
    pub(crate) fn reveal(&self, at: usize) {
        if at == 0 {
            let mut offset = self.scroll.offset();
            offset.y = gpui_kit::Pixels::ZERO;
            self.scroll.set_offset(offset);
        } else {
            self.scroll.scroll_to_item(at);
        }
    }

    /// How far the list is scrolled down.
    #[cfg(test)]
    pub(crate) fn scrolled(&self) -> f32 {
        (-self.scroll.offset().y).into()
    }

    /// `pane`, which the list is drawn in, taking the keyboard and
    /// telling `moved` of each move asked for, and whether its key is
    /// held.
    pub(crate) fn pane<V: 'static>(
        &self,
        pane: gpui_kit::Div,
        cx: &Context<V>,
        moved: impl Fn(&mut V, ListMove, bool, &mut Context<V>) + 'static,
    ) -> gpui_kit::Div {
        pane.track_focus(&self.focus_handle(cx))
            .on_key_down(on_key(cx, moved))
    }

    /// `list`, which scrolls its own rows, scrolled by [`Self::reveal`].
    pub(crate) fn scrolls(&self, list: Stateful<gpui_kit::Div>) -> Stateful<gpui_kit::Div> {
        list.track_scroll(&self.scroll)
    }

    /// Whether the keyboard is on the list's pane.
    pub(crate) fn is_focused(&self, window: &Window) -> bool {
        self.focus
            .get()
            .is_some_and(|focus| focus.is_focused(window))
    }

    /// Runs `read` once the selection has rested for [`SETTLE`]; a move
    /// before then starts the wait anew.
    pub(crate) fn settle<V: 'static>(
        &mut self,
        cx: &mut Context<V>,
        read: impl FnOnce(&mut V, &mut Context<V>) + 'static,
    ) {
        self.settle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, read);
        }));
    }

    /// Whether a selection moved by a held key still waits to be read.
    pub(crate) fn settling(&self) -> bool {
        self.settle.is_some()
    }

    /// The wait is over, or what is selected was read otherwise.
    pub(crate) fn settled(&mut self) {
        self.settle = None;
    }
}

/// A key listener for a list, telling `moved` of each move asked for.
fn on_key<V: 'static>(
    cx: &Context<V>,
    moved: impl Fn(&mut V, ListMove, bool, &mut Context<V>) + 'static,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |this, event: &KeyDownEvent, _, cx| {
        if let Some(to) = ListMove::of(&event.keystroke) {
            moved(this, to, event.is_held, cx);
            cx.stop_propagation();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_stop_at_the_ends_and_start_from_them() {
        assert_eq!(ListMove::Down.from(None, 3), Some(0));
        assert_eq!(ListMove::Up.from(None, 3), Some(2));
        assert_eq!(ListMove::Down.from(Some(1), 3), Some(2));
        assert_eq!(ListMove::Down.from(Some(2), 3), Some(2));
        assert_eq!(ListMove::Up.from(Some(0), 3), Some(0));
        assert_eq!(ListMove::First.from(Some(2), 3), Some(0));
        assert_eq!(ListMove::Last.from(None, 3), Some(2));
        assert_eq!(ListMove::Down.from(None, 0), None);
    }

    #[test]
    fn only_plain_keys_move() {
        fn key(text: &'static str) -> Option<ListMove> {
            ListMove::of(&Keystroke::parse(text).unwrap())
        }
        assert_eq!(key("down"), Some(ListMove::Down));
        assert_eq!(key("up"), Some(ListMove::Up));
        assert_eq!(key("home"), Some(ListMove::First));
        assert_eq!(key("end"), Some(ListMove::Last));
        assert_eq!(key("shift-down"), None);
        assert_eq!(key("cmd-up"), None);
        assert_eq!(key("j"), None);
    }
}
