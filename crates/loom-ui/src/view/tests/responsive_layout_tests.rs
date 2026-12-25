use super::{
    COMPACT_REVIEW_WIDTH, COMPACT_SIDEBAR_WIDTH, CoveringSurface, FULL_REVIEW_WIDTH,
    FULL_SIDEBAR_WIDTH, PHONE_TOUCH_TARGET, SettingsSection, responsive_layout,
    responsive_layout_for_size, review_panel_is_visible,
};
use gpui_kit::px;

#[test]
fn compact_windows_use_narrower_navigation_panels() {
    let layout = responsive_layout(px(959.));
    assert_eq!(layout.sidebar_width, COMPACT_SIDEBAR_WIDTH);
    assert_eq!(layout.review_width, COMPACT_REVIEW_WIDTH);
}

#[test]
fn wide_windows_keep_full_navigation_panels() {
    let layout = responsive_layout(px(960.));
    assert!(!layout.phone);
    assert_eq!(layout.sidebar_width, FULL_SIDEBAR_WIDTH);
    assert_eq!(layout.review_width, px(420.));
    let wide_layout = responsive_layout(px(1400.));
    assert_eq!(wide_layout.review_width, FULL_REVIEW_WIDTH);
}

#[test]
fn phone_windows_show_single_column_and_full_width_panels() {
    let layout = responsive_layout(px(390.));
    assert!(layout.phone);
    assert_eq!(layout.sidebar_width, px(390.));
    assert_eq!(layout.review_width, px(390.));
}

#[test]
fn very_narrow_phones_keep_the_session_drawer_in_view() {
    let layout = responsive_layout(px(280.));
    assert!(layout.phone);
    assert_eq!(layout.sidebar_width, px(280.));
    assert_eq!(layout.review_width, px(280.));
}

#[test]
fn phone_layouts_expand_interactive_targets_for_touch() {
    let phone = responsive_layout(px(390.));
    let desktop = responsive_layout(px(1280.));
    assert_eq!(phone.control_size(), PHONE_TOUCH_TARGET);
    assert!(phone.control_size() > desktop.control_size());
    assert!(phone.nav_row_padding() > desktop.nav_row_padding());
    assert!(phone.nav_row_font_size().0 > desktop.nav_row_font_size().0);
}

#[test]
fn review_panel_visibility_is_a_pure_layout_decision() {
    let desktop = responsive_layout(px(1280.));
    assert!(review_panel_is_visible(desktop, true, 1, None));
    assert!(!review_panel_is_visible(desktop, false, 1, None));
    assert!(!review_panel_is_visible(desktop, true, 0, None));
    // A covering surface that takes the width the column would use hides it.
    for surface in [
        CoveringSurface::Settings(SettingsSection::Agents),
        CoveringSurface::GitHubLogin,
    ] {
        assert!(!review_panel_is_visible(desktop, true, 1, Some(surface)));
    }
    assert!(review_panel_is_visible(
        desktop,
        true,
        1,
        Some(CoveringSurface::ArchivedSessions)
    ));
    assert!(!review_panel_is_visible(
        responsive_layout(px(390.)),
        true,
        1,
        None
    ));
}

#[test]
fn landscape_phones_keep_touch_sized_controls_with_wide_sidebar() {
    let landscape = responsive_layout_for_size(px(844.), px(390.), false);
    assert!(!landscape.phone);
    assert!(landscape.compact_height);
    assert!(landscape.touch);
    assert_eq!(landscape.control_size(), PHONE_TOUCH_TARGET);
    assert_eq!(landscape.pane_action_size(), PHONE_TOUCH_TARGET);

    let desktop = responsive_layout_for_size(px(1280.), px(800.), false);
    assert!(!desktop.phone);
    assert!(!desktop.compact_height);
    assert!(!desktop.touch);
    assert_eq!(desktop.control_size(), px(24.));

    let touch_tablet = responsive_layout_for_size(px(1024.), px(768.), true);
    assert!(!touch_tablet.phone);
    assert!(touch_tablet.touch);
    assert_eq!(touch_tablet.control_size(), PHONE_TOUCH_TARGET);
}
