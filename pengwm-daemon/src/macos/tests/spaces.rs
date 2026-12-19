use super::*;

fn state(
    current_type: u32,
    current_space: u64,
    first_user_space: Option<u64>,
) -> DisplaySpaceState {
    DisplaySpaceState {
        display_id: 1,
        current_space,
        current_type,
        first_user_space,
    }
}

#[test]
fn first_user_desktop_is_allowed() {
    assert!(state(SPACE_TYPE_USER, 10, Some(10)).on_first_desktop());
}

#[test]
fn later_user_desktop_is_gated() {
    assert!(!state(SPACE_TYPE_USER, 11, Some(10)).on_first_desktop());
}

#[test]
fn fullscreen_space_is_gated() {
    assert!(!state(SPACE_TYPE_FULLSCREEN, 12, Some(10)).on_first_desktop());
}

#[test]
fn system_space_is_exempt() {
    assert!(state(2, 13, Some(10)).on_first_desktop());
}

#[test]
fn a_display_with_no_user_desktop_is_allowed() {
    assert!(state(SPACE_TYPE_USER, 14, None).on_first_desktop());
}
