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
