//! The app's Dock icon: a badge with the number of unread notifications.

/// What the Dock badge says for `count` unread notifications: nothing for
/// none, and `99+` past 99, as Mail does.
#[must_use]
pub fn badge_label(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=99 => Some(count.to_string()),
        _ => Some("99+".to_owned()),
    }
}

/// Shows `count` on the Dock icon, or clears it at zero. Only on the main
/// thread; elsewhere, and on other systems, it does nothing.
pub fn set_badge(count: usize) {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::NSApplication;
        use objc2_foundation::NSString;

        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let label = badge_label(count).map(|text| NSString::from_str(&text));
        NSApplication::sharedApplication(mtm)
            .dockTile()
            .setBadgeLabel(label.as_deref());
    }
    #[cfg(not(target_os = "macos"))]
    let _ = count;
}

#[cfg(test)]
mod tests {
    use super::badge_label;

    #[test]
    fn counts_up_to_ninety_nine() {
        assert_eq!(badge_label(0), None);
        assert_eq!(badge_label(1).as_deref(), Some("1"));
        assert_eq!(badge_label(99).as_deref(), Some("99"));
        assert_eq!(badge_label(100).as_deref(), Some("99+"));
    }
}
