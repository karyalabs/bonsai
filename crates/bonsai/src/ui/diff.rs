//! Diff: a virtualized patch viewer, unified or side by side, with syntax
//! highlighting, line selection and caller-defined actions on the selection.
//!
//! GPUI Kit's `diff` supplies parsing, virtualization, both layouts, syntax
//! and inline-change highlighting, text copy and keyboard scrolling, and reads
//! the gpuicn theme through the synced Kit theme. gpuicn adds Nova defaults,
//! a read-only mode and an action strip under the selected lines whose
//! buttons report [`DiffIntent`]s with the selected range. Git execution and
//! patch building stay in the application.

use std::{rc::Rc, sync::Arc};

use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    App, ElementId, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Refineable as _, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled, Window, div, prelude::FluentBuilder as _,
};

pub use gpui_kit::component::diff::{
    Diff as KitDiff, DiffAnnotation, DiffChangeIndicator, DiffDecoration, DiffEvent, DiffFile,
    DiffFileStatus, DiffGutterMarker, DiffHoverHighlight, DiffHunkSeparator, DiffLinePosition,
    DiffLineRange, DiffMode, DiffParseError, DiffParseOptions, DiffSide, DiffState,
};

use super::button::{Button, ButtonSize, ButtonVariant};
use super::theme::UiTheme;
use super::tooltip::text_tooltip;
use crate::file_icon::file_icon;

/// An action offered on a selection of lines or on a whole file, such as
/// "Stage lines" or "Discard file".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffAction {
    /// Stable ID reported back in [`DiffIntent`].
    pub id: SharedString,
    /// The button text.
    pub label: SharedString,
    /// An optional leading icon.
    pub icon: Option<LucideIcon>,
    /// Drawn as a destructive button; confirm before acting.
    pub destructive: bool,
}

impl DiffAction {
    /// An action with a stable ID and a visible label.
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            destructive: false,
        }
    }

    /// A leading Lucide icon.
    pub fn icon(mut self, icon: LucideIcon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Marks the action as destructive.
    pub fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = destructive;
        self
    }
}

/// What the person asked to do, with the lines or file it applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffIntent {
    /// The [`DiffAction::id`].
    pub action: SharedString,
    /// The file's path.
    pub path: SharedString,
    /// The selected lines, or `None` for a file action.
    pub range: Option<DiffLineRange>,
}

/// The name of every hunk button's element ID; its integer is the hunk's
/// index in [`DiffHunks`].
const HUNK_MARKER: &str = "diff.hunk";

/// The whole-hunk ranges for [`DiffView::hunk_action`], with their gutter
/// markers built once. Cloning it is cheap, so a frame doesn't copy the
/// ranges or work out the markers' positions again; build it off the main
/// thread when the diff loads. A frame still clones each marker into the
/// diff, which indexes them by line, since GPUI Kit's `Diff` takes them by
/// value.
#[derive(Clone, Default)]
pub struct DiffHunks {
    ranges: Arc<[DiffLineRange]>,
    markers: Arc<[DiffGutterMarker]>,
}

impl DiffHunks {
    pub fn new(ranges: impl IntoIterator<Item = DiffLineRange>) -> Self {
        let ranges: Arc<[DiffLineRange]> = ranges.into_iter().collect();
        let markers = ranges
            .iter()
            .enumerate()
            .map(|(ix, range)| {
                DiffGutterMarker::new(
                    ElementId::named_usize(HUNK_MARKER, ix),
                    DiffLinePosition::new(range.path().clone(), range.side(), range.start()),
                )
            })
            .collect();
        Self { ranges, markers }
    }

    /// The ranges, in the order given.
    pub fn ranges(&self) -> &[DiffLineRange] {
        &self.ranges
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// The range a hunk button stands for, by the index in its ID.
    fn range_of(&self, marker: &DiffGutterMarker) -> Option<&DiffLineRange> {
        match marker.id() {
            ElementId::NamedInteger(name, ix) if name.as_ref() == HUNK_MARKER => {
                self.ranges.get(usize::try_from(*ix).ok()?)
            }
            _ => None,
        }
    }
}

type IntentHandler = Rc<dyn Fn(&DiffIntent, &mut Window, &mut App)>;

/// Renders a [`DiffState`] with Nova defaults. Without actions, or with
/// [`DiffView::read_only`], it is a viewer only: selection and copy still
/// work, and no intent is ever reported.
#[derive(IntoElement)]
pub struct DiffView {
    id: ElementId,
    state: Entity<DiffState>,
    read_only: bool,
    selection_actions: Vec<DiffAction>,
    file_actions: Vec<DiffAction>,
    hunk_action: Option<(DiffAction, DiffHunks)>,
    on_intent: Option<IntentHandler>,
    soft_wrap: bool,
    header_visible: bool,
    hunk_separator: DiffHunkSeparator,
    decorations: Vec<DiffDecoration>,
    style: gpui_kit::StyleRefinement,
}

impl DiffView {
    /// A view of `state`; keep the state in your view and replace its files
    /// with `DiffState::set_files` when the patch changes.
    pub fn new(id: impl Into<ElementId>, state: &Entity<DiffState>) -> Self {
        Self {
            id: id.into(),
            state: state.clone(),
            read_only: false,
            selection_actions: Vec::new(),
            file_actions: Vec::new(),
            hunk_action: None,
            on_intent: None,
            soft_wrap: false,
            header_visible: true,
            hunk_separator: DiffHunkSeparator::Metadata,
            decorations: Vec::new(),
            style: Default::default(),
        }
    }

    /// Backgrounds that mark lines in place, such as moved code.
    pub fn decorations(mut self, decorations: impl IntoIterator<Item = DiffDecoration>) -> Self {
        self.decorations = decorations.into_iter().collect();
        self
    }

    /// How the start of each hunk is marked. Default is the `@@` header.
    pub fn hunk_separator(mut self, separator: DiffHunkSeparator) -> Self {
        self.hunk_separator = separator;
        self
    }

    /// Hides every action, for commit and review diffs.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Actions shown under the selected lines once a selection ends.
    pub fn selection_actions(mut self, actions: impl IntoIterator<Item = DiffAction>) -> Self {
        self.selection_actions = actions.into_iter().collect();
        self
    }

    /// Actions shown in every file header.
    pub fn file_actions(mut self, actions: impl IntoIterator<Item = DiffAction>) -> Self {
        self.file_actions = actions.into_iter().collect();
        self
    }

    /// One action for each of `hunks`, shown as a small icon button in the
    /// gutter beside the hunk's first line, such as "Stage hunk". Its intent
    /// carries the hunk's range. Give the action an icon; the label is its
    /// tooltip and accessible name.
    ///
    /// The buttons take a gutter lane, which changes the state's layout: give
    /// every view of one [`DiffState`] the same hunk action, or none.
    pub fn hunk_action(mut self, action: DiffAction, hunks: DiffHunks) -> Self {
        self.hunk_action = Some((action, hunks));
        self
    }

    /// Shows or hides the file headers, for a view of one file whose path is
    /// already shown elsewhere. Default is shown.
    pub fn header_visible(mut self, visible: bool) -> Self {
        self.header_visible = visible;
        self
    }

    /// Receives each intent. Selection is cleared after a selection action.
    pub fn on_intent(
        mut self,
        handler: impl Fn(&DiffIntent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_intent = Some(Rc::new(handler));
        self
    }

    /// Wraps long lines instead of scrolling horizontally.
    pub fn soft_wrap(mut self, soft_wrap: bool) -> Self {
        self.soft_wrap = soft_wrap;
        self
    }
}

impl Styled for DiffView {
    fn style(&mut self) -> &mut gpui_kit::StyleRefinement {
        &mut self.style
    }
}

/// Where the selection's action strip goes: under the last selected line.
/// `None` in read-only mode, without actions, or without a selection.
pub fn selection_anchor(
    state: &DiffState,
    read_only: bool,
    has_actions: bool,
) -> Option<(DiffLineRange, DiffLinePosition)> {
    if read_only || !has_actions {
        return None;
    }
    let range = state.selected_lines()?;
    let end = DiffLinePosition::new(range.path().clone(), range.end_side(), range.end());
    Some((range, end))
}

/// A file header's name and folder: `src/lib.rs` is `("lib.rs", Some("src"))`.
fn split_path(path: &str) -> (&str, Option<&str>) {
    path.rsplit_once('/')
        .map_or((path, None), |(folder, name)| (name, Some(folder)))
}

/// What a file header says about the change besides its counts.
fn status_label(status: DiffFileStatus) -> Option<&'static str> {
    match status {
        DiffFileStatus::Added => Some("Added"),
        DiffFileStatus::Deleted => Some("Deleted"),
        DiffFileStatus::Renamed => Some("Renamed"),
        DiffFileStatus::Copied => Some("Copied"),
        DiffFileStatus::Conflicted => Some("Conflicted"),
        _ => None,
    }
}

/// What a file header says about a file's mode: a change of the
/// executable bit, from Git's `old mode` / `new mode` lines, or a new file
/// added as executable. `None` when there's nothing to say.
pub(crate) fn mode_label(headers: &[SharedString]) -> Option<SharedString> {
    let mode = |prefix: &str| {
        headers
            .iter()
            .find_map(|line| line.strip_prefix(prefix).map(str::trim))
    };
    if mode("new file mode ") == Some("100755") {
        return Some("Executable".into());
    }
    let (old, new) = (mode("old mode ")?, mode("new mode ")?);
    Some(match (old, new) {
        (_, _) if old == new => return None,
        ("100644", "100755") => "Made executable".into(),
        ("100755", "100644") => "No longer executable".into(),
        _ => format!("Mode {old} → {new}").into(),
    })
}

/// What a renamed file's header names, old then new: only the names when
/// the folder is unchanged, else both full paths. `None` for any other file.
fn rename_names<'a>(old: &'a str, new: &'a str) -> Option<(&'a str, &'a str)> {
    if old == new {
        return None;
    }
    let (old_name, old_folder) = split_path(old);
    let (new_name, new_folder) = split_path(new);
    Some(if old_folder == new_folder {
        (old_name, new_name)
    } else {
        (old, new)
    })
}

/// A file header's content: icon, name, folder, counts with a zero side left
/// out, and the change's status. Mono stays for code; the full path, or both
/// paths of a rename, is in the tooltip on the name and folder. A rename
/// reads `old → new`. A long name truncates, after the folder has given up
/// its room, so the counts and file actions stay in view.
fn file_header(file: &DiffFile, theme: &UiTheme) -> gpui_kit::Stateful<gpui_kit::Div> {
    let c = &theme.colors;
    let path = file.path().clone();
    let (name, folder) = split_path(&path);
    let renamed = match (file.original_path(), file.modified_path()) {
        (Some(old), Some(new)) => rename_names(old, new).map(|(old_name, new_name)| {
            (
                format!("{old} → {new}"),
                old_name.to_owned(),
                new_name.to_owned(),
                // Full paths stand in for the folder.
                old_name != old.as_ref(),
            )
        }),
        _ => None,
    };
    let tip: SharedString = renamed
        .as_ref()
        .map_or_else(|| path.clone(), |(tip, ..)| tip.clone().into());
    let folder = folder.filter(|_| renamed.as_ref().is_none_or(|(.., folder)| *folder));
    // Kit's own header leaves counts off single-column files too.
    let counts = !matches!(
        file.status(),
        DiffFileStatus::Unchanged | DiffFileStatus::Conflicted
    );
    let name_text = |text: String| {
        div()
            .min_w_0()
            .truncate()
            .text_sm()
            .font_weight(gpui_kit::FontWeight::MEDIUM)
            .text_color(c.foreground)
            .child(text)
    };
    let name = match renamed {
        Some((_, old_name, new_name, _)) => div()
            .min_w_0()
            .flex()
            .items_center()
            .gap(theme.spacing.unit * 1.5_f32)
            .child(name_text(old_name))
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("→"),
            )
            .child(name_text(new_name)),
        None => name_text(name.to_owned()),
    };
    div()
        .id(ElementId::Name(format!("diff.file.{path}.header").into()))
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap(theme.spacing.unit * 2_f32)
        .font_family(theme.fonts.body.clone())
        .child(
            lucide(file_icon(std::path::Path::new(path.as_ref())))
                .size(theme.spacing.unit * 3.5_f32)
                .flex_shrink_0()
                .text_color(c.muted_foreground),
        )
        .child(
            div()
                .id(ElementId::Name(format!("diff.file.{path}.title").into()))
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(theme.spacing.unit * 2_f32)
                .tooltip(move |_, cx| text_tooltip(tip.clone(), cx))
                .child(name)
                // No basis of its own: the folder only takes room the name
                // leaves, so it is the first to go.
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .when_some(folder, |this, folder| this.child(folder.to_owned())),
                ),
        )
        .when_some(status_label(file.status()), |this, status| {
            this.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(status),
            )
        })
        .when_some(mode_label(file.extended_headers()), |this, mode| {
            this.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(mode),
            )
        })
        .when(counts && file.additions() > 0, |this| {
            this.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(c.success)
                    .child(format!("+{}", file.additions())),
            )
        })
        .when(counts && file.deletions() > 0, |this| {
            this.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(c.destructive)
                    .child(format!("−{}", file.deletions())),
            )
        })
}

fn action_button(
    id: ElementId,
    action: &DiffAction,
    theme: &UiTheme,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Button {
    Button::new(id)
        .size(ButtonSize::Xs)
        .variant(if action.destructive {
            ButtonVariant::Destructive
        } else {
            ButtonVariant::Outline
        })
        .aria_label(action.label.clone())
        .when_some(action.icon, |button, icon| {
            button.child(lucide(icon).size(theme.spacing.unit * 3.5_f32).text_color(
                if action.destructive {
                    theme.colors.destructive_foreground
                } else {
                    theme.colors.foreground
                },
            ))
        })
        .label(action.label.clone())
        .on_click(move |_, window, cx| on_click(window, cx))
}

/// The box a diff is drawn in. Everything in it reads as typed: Kit's
/// rows take their text style from here, and code with ligatures on
/// draws `..=` and `->` as other characters than the file has.
fn frame(theme: &UiTheme) -> gpui_kit::Div {
    div()
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .relative()
        .rounded(theme.radius.md)
        .border_1()
        .border_color(theme.colors.border)
        .bg(theme.colors.background)
        .font_features(crate::ui::plain_features())
}

impl RenderOnce for DiffView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        // Kit's diff body takes focus on Tab; ring the whole pane then, as
        // `:focus-visible` would, but not after a click.
        let focus_visible = self.state.read(cx).focus_handle(cx).is_focused(window)
            && window.last_input_was_keyboard();
        let anchor = selection_anchor(
            self.state.read(cx),
            self.read_only,
            !self.selection_actions.is_empty(),
        );
        let mut diff = KitDiff::new(&self.state)
            .hover_highlight(DiffHoverHighlight::LineNumber)
            .change_indicator(DiffChangeIndicator::Bars)
            .soft_wrap(self.soft_wrap)
            .header_visible(self.header_visible)
            .hunk_separator(self.hunk_separator)
            .font_family(theme.fonts.mono.clone())
            .decorations(self.decorations);

        if let Some((range, end)) = anchor {
            let actions = Rc::new(self.selection_actions);
            let handler = self.on_intent.clone();
            let state = self.state.clone();
            let strip_theme = theme.clone();
            diff = diff
                .annotations([DiffAnnotation::line(
                    ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "selection".into()),
                    end,
                )])
                .render_annotation(move |_, _, _| {
                    let mut strip = div()
                        .flex()
                        .flex_wrap()
                        .gap(strip_theme.spacing.unit * 2_f32)
                        .px(strip_theme.spacing.unit * 3_f32)
                        .py(strip_theme.spacing.unit * 2_f32)
                        .bg(strip_theme.colors.muted)
                        .border_y_1()
                        .border_color(strip_theme.colors.border)
                        .font_family(strip_theme.fonts.body.clone());
                    for action in actions.iter() {
                        let handler = handler.clone();
                        let state = state.clone();
                        let intent = DiffIntent {
                            action: action.id.clone(),
                            path: range.path().clone(),
                            range: Some(range.clone()),
                        };
                        strip = strip.child(action_button(
                            ElementId::Name(format!("diff.selection.{}", action.id).into()),
                            action,
                            &strip_theme,
                            move |window, cx| {
                                state.update(cx, |state, cx| state.set_selected_lines(None, cx));
                                if let Some(handler) = &handler {
                                    handler(&intent, window, cx);
                                }
                            },
                        ));
                    }
                    strip
                });
        }

        if let Some((action, hunks)) = self
            .hunk_action
            .filter(|(_, hunks)| !self.read_only && !hunks.is_empty())
        {
            let handler = self.on_intent.clone();
            let marker_theme = theme.clone();
            diff = diff
                .gutter_markers(hunks.markers.iter().cloned())
                .render_gutter_marker(move |marker, _, _| {
                    let intent = hunks.range_of(marker).map(|range| DiffIntent {
                        action: action.id.clone(),
                        path: range.path().clone(),
                        range: Some(range.clone()),
                    });
                    let handler = handler.clone();
                    let label = action.label.clone();
                    let theme = marker_theme.clone();
                    Button::new(marker.id().clone())
                        .aria_label(label.clone())
                        .style_with(move |button| {
                            let label = label.clone();
                            super::button::style_button(
                                button,
                                false,
                                ButtonVariant::Ghost,
                                ButtonSize::IconXs,
                                &theme,
                            )
                            .tooltip(move |_, cx| super::tooltip::text_tooltip(label.clone(), cx))
                        })
                        .when_some(action.icon, |button, icon| {
                            button.child(
                                lucide(icon)
                                    .size(marker_theme.spacing.unit * 3.5_f32)
                                    .text_color(marker_theme.colors.foreground),
                            )
                        })
                        .on_click(move |_, window, cx| {
                            if let (Some(handler), Some(intent)) = (&handler, &intent) {
                                handler(intent, window, cx);
                            }
                        })
                });
        }

        // Our own header content, in the vocabulary of the Changes list: icon,
        // name, folder and counts in the UI font. Kit keeps the shell, the
        // separator and the collapse button.
        let actions = Rc::new(if self.read_only {
            Vec::new()
        } else {
            self.file_actions
        });
        let handler = self.on_intent;
        let header_theme = theme.clone();
        diff = diff.render_header(move |file, _, _| {
            let mut row = file_header(file, &header_theme);
            if actions.is_empty() {
                return row;
            }
            let mut buttons = div().flex().flex_shrink_0().gap(header_theme.spacing.unit);
            for action in actions.iter() {
                let handler = handler.clone();
                let intent = DiffIntent {
                    action: action.id.clone(),
                    path: file.path().clone(),
                    range: None,
                };
                buttons = buttons.child(action_button(
                    ElementId::Name(format!("diff.file.{}.{}", file.path(), action.id).into()),
                    action,
                    &header_theme,
                    move |window, cx| {
                        if let Some(handler) = &handler {
                            handler(&intent, window, cx);
                        }
                    },
                ));
            }
            row = row.child(buttons);
            row
        });

        let mut root = frame(&theme)
            .child(diff.size_full())
            // A 2 px ring drawn inside the edge, as a 1 px border recolour
            // is hard to see and an outer ring would be clipped by the panes
            // around it.
            .when(focus_visible, |root| {
                root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(theme.radius.md)
                        .border_2()
                        .border_color(theme.colors.ring),
                )
            });
        root.style().refine(&self.style);
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AppContext as _, Context, Render, TestAppContext, VisualTestContext};

    const PATCH: &str = "diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,4 +1,5 @@
 fn main() {
-    println!(\"old\");
+    println!(\"new\");
+    println!(\"more\");
 }

";

    #[test]
    fn a_rename_names_both_sides() {
        assert_eq!(
            rename_names("src/old.rs", "src/new.rs"),
            Some(("old.rs", "new.rs"))
        );
        assert_eq!(
            rename_names("src/a.rs", "lib/a.rs"),
            Some(("src/a.rs", "lib/a.rs"))
        );
        assert_eq!(rename_names("a.rs", "src/a.rs"), Some(("a.rs", "src/a.rs")));
        assert_eq!(rename_names("src/a.rs", "src/a.rs"), None);
    }

    #[test]
    fn a_mode_change_names_the_executable_bit() {
        let label = |patch: &str| {
            let files = DiffFile::parse(patch).unwrap();
            mode_label(files[0].extended_headers())
        };
        assert_eq!(
            label("diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n"),
            Some("Made executable".into())
        );
        assert_eq!(
            label("diff --git a/run.sh b/run.sh\nold mode 100755\nnew mode 100644\n"),
            Some("No longer executable".into())
        );
        assert_eq!(
            label("diff --git a/a b/a\nold mode 100644\nnew mode 100600\n"),
            Some("Mode 100644 → 100600".into())
        );
        assert_eq!(
            label("diff --git a/a b/a\nnew file mode 100755\nindex 0000000..e69de29\n"),
            Some("Executable".into())
        );
        assert_eq!(label(PATCH), None);
    }

    /// Code in a diff is drawn as the file has it: Geist Mono's ligatures
    /// would draw `..=` over the letter before it.
    #[gpui_kit::test]
    fn a_diff_draws_code_without_ligatures(cx: &mut TestAppContext) {
        cx.update(super::super::theme::init);
        let theme = cx.update(|cx| UiTheme::read(cx).clone());
        let features = frame(&theme).style().text.font_features.clone();
        let features = features.expect("the diff sets its font features");
        for off in ["calt", "liga", "dlig"] {
            assert!(
                features.0.iter().any(|(tag, on)| tag == off && *on == 0),
                "{off} is off: {:?}",
                features.0
            );
        }
    }

    #[test]
    fn parses_a_git_patch() {
        let files = DiffFile::parse(PATCH).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path().as_ref(), "src/lib.rs");
        assert_eq!((files[0].additions(), files[0].deletions()), (2, 1));
    }

    struct Probe {
        state: Entity<DiffState>,
        read_only: bool,
        intents: Rc<std::cell::RefCell<Vec<DiffIntent>>>,
    }

    impl Render for Probe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size(gpui_kit::px(600.)).child(
                DiffView::new("probe", &self.state)
                    .read_only(self.read_only)
                    .selection_actions([
                        DiffAction::new("stage", "Stage lines").icon(LucideIcon::Plus)
                    ])
                    .file_actions([DiffAction::new("discard", "Discard").destructive(true)])
                    .hunk_action(
                        DiffAction::new("stage-hunk", "Stage hunk").icon(LucideIcon::Plus),
                        DiffHunks::new([DiffLineRange::new(
                            "src/lib.rs",
                            DiffSide::Original,
                            2,
                            2,
                        )
                        .with_end_side(DiffSide::Modified)]),
                    )
                    .header_visible(true)
                    .on_intent({
                        let intents = self.intents.clone();
                        move |intent, _, _| intents.borrow_mut().push(intent.clone())
                    }),
            )
        }
    }

    #[test]
    fn hunk_buttons_find_their_range_by_index() {
        let ranges = [
            DiffLineRange::new("a.rs", DiffSide::Modified, 3, 4),
            DiffLineRange::new("b.rs", DiffSide::Original, 1, 1),
            DiffLineRange::new("b.rs", DiffSide::Original, 9, 12),
        ];
        let hunks = DiffHunks::new(ranges.clone());
        assert_eq!(hunks.ranges(), ranges);
        for (marker, range) in hunks.markers.iter().zip(&ranges) {
            assert_eq!(hunks.range_of(marker), Some(range));
            assert_eq!(marker.position().path(), range.path());
            assert_eq!(marker.position().side(), range.side());
            assert_eq!(marker.position().line(), range.start());
        }
        let stranger = DiffGutterMarker::new(
            "other",
            DiffLinePosition::new("a.rs", DiffSide::Modified, 3),
        );
        assert_eq!(hunks.range_of(&stranger), None);
        assert!(DiffHunks::default().is_empty());
    }

    #[gpui_kit::test]
    fn the_selection_strip_follows_the_selection_and_read_only_hides_it(cx: &mut TestAppContext) {
        cx.update(super::super::theme::init);
        let state = cx.new(|cx| DiffState::new(DiffFile::parse(PATCH).unwrap(), cx));
        state.read_with(cx, |state, _| {
            assert!(
                selection_anchor(state, false, true).is_none(),
                "nothing selected"
            );
        });
        let range = DiffLineRange::new("src/lib.rs", DiffSide::Modified, 2, 3);
        state.update(cx, |state, cx| {
            state.set_selected_lines(Some(range.clone()), cx)
        });
        state.read_with(cx, |state, _| {
            let (selected, end) = selection_anchor(state, false, true).unwrap();
            assert_eq!(selected, range);
            assert_eq!(end.line(), 3);
            assert!(selection_anchor(state, true, true).is_none(), "read-only");
            assert!(
                selection_anchor(state, false, false).is_none(),
                "no actions"
            );
        });

        // One state per view: views of one state with and without hunk
        // buttons lay it out differently, so each would re-measure it for
        // the other on every frame.
        for read_only in [false, true] {
            let probe_state = cx.new(|cx| DiffState::new(DiffFile::parse(PATCH).unwrap(), cx));
            probe_state.update(cx, |state, cx| {
                state.set_selected_lines(Some(range.clone()), cx);
            });
            let window = cx.add_window(move |_, _| Probe {
                state: probe_state,
                read_only,
                intents: Rc::default(),
            });
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            for mode in [
                super::super::theme::ThemeMode::Light,
                super::super::theme::ThemeMode::Dark,
            ] {
                cx.update(|_, cx| UiTheme::switch(cx, mode));
                cx.update(|window, cx| window.draw(cx).clear(cx));
            }
        }
    }
}
