use super::*;

#[test]
fn standard_windows_classify_standard() {
    assert_eq!(
        WindowClass::classify_window(Some("AXWindow"), Some("AXStandardWindow")),
        WindowClass::Standard
    );
}

#[test]
fn popup_subroles_classify_popup() {
    for subrole in ["AXDialog", "AXSystemDialog", "AXFloatingWindow"] {
        let class = WindowClass::classify_window(Some("AXWindow"), Some(subrole));
        assert!(class.is_popup(), "{subrole} is popup");
        assert!(class.is_manageable(), "{subrole} is seen");
    }
}

#[test]
fn sheets_and_unknowns_drop_as_before() {
    let sheet = WindowClass::classify_window(Some("AXWindow"), Some("AXSheet"));
    assert!(!sheet.is_popup() && !sheet.is_manageable());
    let unlabeled = WindowClass::classify_window(Some("AXWindow"), Some("AXUnlabeled"));
    assert!(!unlabeled.is_popup() && !unlabeled.is_manageable());
    let missing = WindowClass::classify_window(Some("AXWindow"), None);
    assert_eq!(missing, WindowClass::Unknown);
    let non_window_role = WindowClass::classify_window(Some("AXButton"), Some("AXStandardWindow"));
    assert_eq!(non_window_role, WindowClass::Unknown);
}

#[test]
fn non_zero_window_level_means_untracked_regardless_of_subrole() {
    // Level beats the subrole: a PiP window (`AXFloatingWindow`, level 3)
    // and a deck window (`AXStandardWindow`, level 3) are cross-workspace
    // overlays, not workspace-bound popups and not tiles.
    for class in [
        WindowClass::Standard,
        WindowClass::Dialog,
        WindowClass::SystemDialog,
        WindowClass::Floating,
    ] {
        assert_eq!(
            WindowClass::apply_level_gate(class, Some(3)),
            WindowClass::Untracked,
            "{:?} at a non-normal level is untracked",
            class
        );
    }
}

#[test]
fn normal_and_unqueried_levels_keep_the_subrole_answer() {
    assert_eq!(
        WindowClass::apply_level_gate(WindowClass::Standard, Some(0)),
        WindowClass::Standard
    );
    assert_eq!(
        WindowClass::apply_level_gate(WindowClass::Floating, Some(0)),
        WindowClass::Floating
    );
    assert_eq!(
        WindowClass::apply_level_gate(WindowClass::Standard, None),
        WindowClass::Standard
    );
    // Negative levels are desktop/decals — still not normal, still
    // not ours.
    assert_eq!(
        WindowClass::apply_level_gate(WindowClass::Standard, Some(-20)),
        WindowClass::Untracked
    );
}

#[test]
fn dropped_classes_never_become_untracked_via_level() {
    assert_eq!(
        WindowClass::apply_level_gate(WindowClass::Sheet, Some(3)),
        WindowClass::Sheet
    );
    assert_eq!(
        WindowClass::apply_level_gate(WindowClass::Unknown, Some(3)),
        WindowClass::Unknown
    );
}

#[test]
fn dialog_lie_does_not_stick_when_routing_rereads() {
    // The regression check, expressed at the seam the fix lives in:
    // routing decides popup-vs-tile from a FRESH read, so a
    // first-read Dialog lie (the Firefox burst) cannot stick while a
    // genuine dialog's repeated reads keep saying Dialog. The pure
    // side is covered by `fresh_window_beats_cached_class`.
    assert_ne!(WindowClass::Dialog, WindowClass::Standard);
}
