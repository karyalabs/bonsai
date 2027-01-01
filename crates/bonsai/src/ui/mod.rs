//! gpuicn components, re-exported from the `gpuicn` crate.
//! `gpuicn eject <component>` copies one here to edit; its `pub mod` replaces the crate's.
pub use gpuicn::*;
pub mod app_theme;
// Ejected (2026-12 redesign): ranks matches instead of filtering in place.
pub mod command;
// Ejected (2026-12 redesign): picks how hunks are separated.
pub mod diff;

/// Font features for text that must read as typed, such as command lines
/// and code in a diff: no ligatures or contextual forms. In Geist Mono
/// those pull a hyphen over the space before it ("fetch--prune") and draw
/// `..=` over the letter before it.
#[must_use]
pub fn plain_features() -> gpui_kit::FontFeatures {
    static PLAIN: std::sync::LazyLock<gpui_kit::FontFeatures> = std::sync::LazyLock::new(|| {
        gpui_kit::FontFeatures(std::sync::Arc::new(vec![
            ("calt".into(), 0),
            ("liga".into(), 0),
            ("dlig".into(), 0),
        ]))
    });
    PLAIN.clone()
}

/// Text that is code: a file's lines, a log's, a diff's.
pub trait CodeText: gpui_kit::Styled + Sized {
    /// Draws this element's text as code, as the file has it: in the
    /// `mono` font with no ligatures or contextual forms (see
    /// [`plain_features`]). What is inside takes it from here.
    #[must_use]
    fn code_font(self, mono: &gpui_kit::SharedString) -> Self {
        self.font_family(mono.clone())
            .font_features(plain_features())
    }
}

impl<E: gpui_kit::Styled> CodeText for E {}

/// "1,234" for 1234.
#[must_use]
pub fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Styles a primary button that can't act yet, such as Commit with no
/// summary: a faint primary fill with readable text, no hover change and the
/// default cursor. gpuicn's disabled look halves the whole button's opacity,
/// which leaves the label hard to read in both themes. The button itself
/// stays enabled, so a click can still point at what's missing. Its click
/// handler must check it can act: Enter and Space on the focused button run
/// the same handler.
pub fn inactive_primary<
    T: gpui_kit::Styled + gpui_kit::InteractiveElement + gpui_kit::prelude::FluentBuilder,
>(
    base: T,
    size: button::ButtonSize,
    theme: &theme::UiTheme,
) -> T {
    let c = &theme.colors;
    // Styled as disabled for no hover, then the dimming and blocked cursor
    // are undone.
    button::style_button(base, true, button::ButtonVariant::Default, size, theme)
        .opacity(1.)
        .cursor_default()
        .bg(c.primary.opacity(0.16))
        .text_color(c.accent_foreground)
}

/// Styles an outline or ghost button that can't act yet, such as Save
/// Progress while a conflict is being edited: muted label, plain border, no
/// hover change and the default cursor, at full opacity like
/// [`inactive_primary`]. The caller gives it a tooltip that says why.
pub fn inactive_outline<
    T: gpui_kit::Styled + gpui_kit::InteractiveElement + gpui_kit::prelude::FluentBuilder,
>(
    base: T,
    variant: button::ButtonVariant,
    size: button::ButtonSize,
    theme: &theme::UiTheme,
) -> T {
    let c = &theme.colors;
    let outline = !matches!(variant, button::ButtonVariant::Ghost);
    button::style_button(base, true, variant, size, theme)
        .opacity(1.)
        .cursor_default()
        .text_color(c.muted_foreground)
        .when(outline, |this| this.border_color(c.border))
}

/// What a list with nothing in it shows: an icon, a title and a line under it.
pub(crate) fn placeholder(
    icon: gpui_icons::LucideIcon,
    title: &str,
    detail: &str,
    cx: &gpui_kit::App,
) -> gpui_kit::AnyElement {
    use gpui_kit::{IntoElement as _, ParentElement as _, Styled as _, div, px};
    let c = &theme::UiTheme::read(cx).colors;
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.))
        .px(px(24.))
        .py(px(48.))
        .child(
            gpui_icons::lucide(icon)
                .size(px(22.))
                .text_color(c.muted_foreground),
        )
        .child(
            div()
                .text_sm()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(px(320.))
                .text_center()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(detail.to_owned()),
        )
        .into_any_element()
}

#[cfg(test)]
mod code_text_tests {
    use gpui_kit::{Styled as _, div};

    use super::CodeText as _;

    /// Code is drawn as the file has it: in Geist Mono, ligatures and
    /// contextual forms draw `..=`, `->` and `--` as other characters.
    #[test]
    fn code_is_drawn_in_the_mono_font_without_ligatures() {
        let mut code = div().code_font(&"Geist Mono".into());
        let text = &code.style().text;
        assert_eq!(text.font_family.as_deref(), Some("Geist Mono"));
        let features = text.font_features.clone().expect("font features are set");
        for off in ["calt", "liga", "dlig"] {
            assert!(
                features.0.iter().any(|(tag, on)| tag == off && *on == 0),
                "{off} is off: {:?}",
                features.0
            );
        }
    }

    /// Every view that draws code draws it that way: a file's lines in
    /// Blame, the conflict editor (each side, the lines around, and the
    /// box the resolved text is typed in), a CI job's log, a file's
    /// preview and the lines a search finds, a commit's word diff, a
    /// suggested change, a lost file's first lines, the lines Check finds
    /// a branch version's diff of diffs and the path over a pull
    /// request's file. Diffs set it on their frame (`ui::diff`) and a
    /// pull request's on each line (`hosted::files`).
    #[test]
    fn every_code_view_draws_code_without_ligatures() {
        let views = [
            ("blame_view.rs", include_str!("../blame_view.rs"), 1),
            ("conflict_view.rs", include_str!("../conflict_view.rs"), 3),
            ("log_viewer.rs", include_str!("../log_viewer.rs"), 1),
            ("files.rs", include_str!("../files.rs"), 2),
            ("diff_pane.rs", include_str!("../diff_pane.rs"), 1),
            (
                "hosted/line_comments.rs",
                include_str!("../hosted/line_comments.rs"),
                1,
            ),
            // The path over a pull request's file.
            ("hosted/files.rs", include_str!("../hosted/files.rs"), 1),
            (
                "workspace/lost_files.rs",
                include_str!("../workspace/lost_files.rs"),
                1,
            ),
            (
                "workspace/check.rs",
                include_str!("../workspace/check.rs"),
                1,
            ),
            (
                "workspace/branch_versions.rs",
                include_str!("../workspace/branch_versions.rs"),
                1,
            ),
        ];
        for (name, source, places) in views {
            assert_eq!(
                source.matches(".code_font(").count(),
                places,
                "{name} draws code in {places} places"
            );
        }
        for (name, source) in [
            ("ui/diff.rs", include_str!("diff.rs")),
            ("hosted/files.rs", include_str!("../hosted/files.rs")),
        ] {
            assert!(
                source.contains(".font_features(crate::ui::plain_features())"),
                "{name}"
            );
        }
    }
}
