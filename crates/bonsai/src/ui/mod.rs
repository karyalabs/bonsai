//! gpuicn components, re-exported from the `gpuicn` crate.
//! `gpuicn eject <component>` copies one here to edit; its `pub mod` replaces the crate's.
pub use gpuicn::*;
pub mod app_theme;
// Ejected (2026-12 redesign): ranks matches instead of filtering in place.
pub mod command;
// Ejected (2026-12 redesign): picks how hunks are separated.
pub mod diff;

/// Styles a primary button that can't act yet, such as Commit with no
/// summary: a faint primary fill with readable text, no hover change and the
/// default cursor. gpuicn's disabled look halves the whole button's opacity,
/// which leaves the label hard to read in both themes. The button itself
/// stays enabled, so a click can still point at what's missing.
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
