use super::*;
use crate::adapter::WindowClass;

#[test]
fn classify_cf_strings_maps_all_roles_and_subroles_without_heap_strings() {
    let win = cf::cf_string_from_str("AXWindow").unwrap();
    let std_sub = cf::cf_string_from_str("AXStandardWindow").unwrap();
    let dlg_sub = cf::cf_string_from_str("AXDialog").unwrap();
    let sys_sub = cf::cf_string_from_str("AXSystemDialog").unwrap();
    let flt_sub = cf::cf_string_from_str("AXFloatingWindow").unwrap();
    let sht_sub = cf::cf_string_from_str("AXSheet").unwrap();
    let btn_role = cf::cf_string_from_str("AXButton").unwrap();
    let long_role = cf::cf_string_from_str(&"A".repeat(200)).unwrap();

    unsafe {
        assert_eq!(
            classify_cf_strings(Some(win.ptr()), Some(std_sub.ptr())),
            WindowClass::Standard
        );
        assert_eq!(
            classify_cf_strings(Some(win.ptr()), Some(dlg_sub.ptr())),
            WindowClass::Dialog
        );
        assert_eq!(
            classify_cf_strings(Some(win.ptr()), Some(sys_sub.ptr())),
            WindowClass::SystemDialog
        );
        assert_eq!(
            classify_cf_strings(Some(win.ptr()), Some(flt_sub.ptr())),
            WindowClass::Floating
        );
        assert_eq!(
            classify_cf_strings(Some(win.ptr()), Some(sht_sub.ptr())),
            WindowClass::Sheet
        );
        assert_eq!(
            classify_cf_strings(Some(win.ptr()), None),
            WindowClass::Unknown
        );
        assert_eq!(
            classify_cf_strings(Some(btn_role.ptr()), Some(std_sub.ptr())),
            WindowClass::Unknown
        );
        assert_eq!(
            classify_cf_strings(Some(long_role.ptr()), Some(std_sub.ptr())),
            WindowClass::Unknown
        );
        assert_eq!(
            classify_cf_strings(None, Some(std_sub.ptr())),
            WindowClass::Unknown
        );
    }
}
