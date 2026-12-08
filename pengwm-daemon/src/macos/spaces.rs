//! Read-only macOS native-Space query — the detector behind the WM's
//! Space gate (ADR-0007).
//!
//! macOS Spaces are invisible to AX and to public CG: `kCGWindowWorkspace`
//! reads 0 on modern macOS. The WindowServer's own per-display space list
//! lives in SkyLight's `SLSCopyManagedDisplaySpaces`, the same read-only
//! SPI yabai/AeroSpace read. PengWM only *reads* here — `dlopen` + `dlsym`,
//! no injection, no SIP changes.
//!
//! Gate semantics: a display is on its first desktop iff its current space
//! is the first user desktop (`type 0`) in that display's ordered space
//! list. Fullscreen (`type 4`) and system (`type 2`) spaces are exempt —
//! the existing fullscreen parking machinery owns those transitions. A
//! display missing from the snapshot is treated as allowed by the state
//! layer (fail open).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_void, CString};
use std::sync::OnceLock;

use super::cf::{
    self, CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef, CFDictionaryRef, CFRef, CFStringRef,
    CFUUIDRef,
};

const SKYLIGHT_PATH: &str =
    "/System/Library/PrivateFrameworks/SkyLight.framework/Versions/A/SkyLight";

/// SkyLight's space type for a normal user desktop.
pub const SPACE_TYPE_USER: u32 = 0;

/// One display's native-space state, as answered by the WindowServer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplaySpaceState {
    pub display_id: u32,
    pub current_space: u64,
    pub current_type: u32,
    /// First `type 0` space in the display's ordered list — the one
    /// desktop PengWM is allowed to manage on that display.
    pub first_user_space: Option<u64>,
}

impl DisplaySpaceState {
    /// The gate decision: true when the WM may act on this display.
    pub fn on_first_desktop(&self) -> bool {
        if self.current_type != SPACE_TYPE_USER {
            return true;
        }
        self.first_user_space
            .map(|first| first == self.current_space)
            .unwrap_or(true)
    }
}

/// One resolved SkyLight entry point. The dlopen handle is intentionally
/// never closed: these live for the process lifetime.
struct Symbols {
    main_connection: unsafe extern "C" fn() -> u32,
    copy_managed_display_spaces: unsafe extern "C" fn(u32) -> CFArrayRef,
    space_get_type: unsafe extern "C" fn(u32, u64) -> u32,
    display_id_from_uuid: unsafe extern "C" fn(CFUUIDRef) -> u32,
}

thread_local! {
    /// Cached `Display Identifier` UUID string → `CGDirectDisplayID`, cleared on
    /// display hotplug / topology refresh so steady-state 100 ms Space polls
    /// skip `CFUUIDCreateFromString` allocations.
    static UUID_DISPLAY_CACHE: RefCell<HashMap<String, u32>> = RefCell::new(HashMap::new());
}

/// Clear the display UUID → `CGDirectDisplayID` cache (called on display
/// hotplug / topology refresh).
pub fn invalidate_uuid_cache() {
    UUID_DISPLAY_CACHE.with(|cache| cache.borrow_mut().clear());
}

unsafe fn resolve_display_id(
    uuid_str: CFStringRef,
    display_id_from_uuid: unsafe extern "C" fn(CFUUIDRef) -> u32,
) -> Option<u32> {
    let mut buf = [0u8; 64];
    if let Some(s) = cf::cf_string_as_utf8(uuid_str, &mut buf) {
        if let Some(id) = UUID_DISPLAY_CACHE.with(|cache| cache.borrow().get(s).copied()) {
            return (id != 0).then_some(id);
        }
        let uuid = cf::uuid_from_cf_string(uuid_str)?;
        let id = display_id_from_uuid(uuid.ptr());
        if id != 0 {
            UUID_DISPLAY_CACHE.with(|cache| {
                cache.borrow_mut().insert(s.to_owned(), id);
            });
            return Some(id);
        }
        return None;
    }
    let uuid = cf::uuid_from_cf_string(uuid_str)?;
    let id = display_id_from_uuid(uuid.ptr());
    (id != 0).then_some(id)
}

/// Visit each display's native-space state without heap-allocating a `Vec`.
/// Returns `None` when SkyLight (or one of the symbols) is unavailable.
pub fn try_visit_states(mut visit: impl FnMut(DisplaySpaceState)) -> Option<()> {
    let syms = symbols()?;
    unsafe {
        let cid = (syms.main_connection)();
        let array_ref = (syms.copy_managed_display_spaces)(cid);
        let array = CFRef::from_create(array_ref)?;
        let raw_array = array.ptr();
        let count = CFArrayGetCount(raw_array);
        for i in 0..count {
            let display_ref = CFArrayGetValueAtIndex(raw_array, i) as CFDictionaryRef;
            if display_ref.is_null() {
                continue;
            }
            let Some(uuid_str) = cf::dict_get_cf_string(display_ref, "Display Identifier") else {
                continue;
            };
            let Some(display_id) = resolve_display_id(uuid_str, syms.display_id_from_uuid) else {
                continue;
            };
            let Some(current_ref) = cf::dict_get_dict(display_ref, "Current Space") else {
                continue;
            };
            let Some(current_space) = cf::dict_get_i64(current_ref, "id64") else {
                continue;
            };
            let current_space = current_space as u64;
            let current_type = (syms.space_get_type)(cid, current_space);
            visit(DisplaySpaceState {
                display_id,
                current_space,
                current_type,
                first_user_space: first_user_space(cid, display_ref, syms),
            });
        }
        Some(())
    }
}

/// The per-display native-space snapshot. `None` when SkyLight (or one of
/// the symbols) is unavailable — the state layer then leaves every display
/// fully managed.
pub fn snapshot() -> Option<Vec<DisplaySpaceState>> {
    let mut out = Vec::new();
    try_visit_states(|state| out.push(state))?;
    Some(out)
}

fn symbols() -> Option<&'static Symbols> {
    static SYMBOLS: OnceLock<Option<Symbols>> = OnceLock::new();
    SYMBOLS.get_or_init(load).as_ref()
}

fn load() -> Option<Symbols> {
    // SAFETY: fixed framework path, symbol names are NUL-terminated
    // CStrings that outlive the calls, and every pointer is checked.
    unsafe {
        let path = CString::new(SKYLIGHT_PATH).ok()?;
        let handle = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
        if handle.is_null() {
            log::warn!(
                "native-space gate: SkyLight unavailable — every display stays fully managed"
            );
            return None;
        }
        let main_connection = resolve(handle, "CGSMainConnectionID")?;
        let copy_managed_display_spaces = resolve(handle, "SLSCopyManagedDisplaySpaces")?;
        let space_get_type = resolve(handle, "SLSSpaceGetType")?;
        let display_id_from_uuid = resolve(handle, "CGDisplayGetDisplayIDFromUUID")?;
        let main_connection: unsafe extern "C" fn() -> u32 = std::mem::transmute(main_connection);
        let copy_managed_display_spaces: unsafe extern "C" fn(u32) -> CFArrayRef =
            std::mem::transmute(copy_managed_display_spaces);
        let space_get_type: unsafe extern "C" fn(u32, u64) -> u32 =
            std::mem::transmute(space_get_type);
        let display_id_from_uuid: unsafe extern "C" fn(CFUUIDRef) -> u32 =
            std::mem::transmute(display_id_from_uuid);
        Some(Symbols {
            main_connection,
            copy_managed_display_spaces,
            space_get_type,
            display_id_from_uuid,
        })
    }
}

unsafe fn resolve(handle: *mut c_void, name: &str) -> Option<*mut c_void> {
    let name = CString::new(name).ok()?;
    let symbol = libc::dlsym(handle, name.as_ptr());
    if symbol.is_null() {
        log::warn!(
            "native-space gate: SkyLight symbol {} unavailable — every display stays fully managed",
            name.to_string_lossy()
        );
        return None;
    }
    Some(symbol)
}

unsafe fn first_user_space(cid: u32, display: CFDictionaryRef, syms: &Symbols) -> Option<u64> {
    let spaces_ref = cf::dict_get_array(display, "Spaces")?;
    for i in 0..CFArrayGetCount(spaces_ref) {
        let space_ref = CFArrayGetValueAtIndex(spaces_ref, i) as CFDictionaryRef;
        if space_ref.is_null() {
            continue;
        }
        let Some(id) = cf::dict_get_i64(space_ref, "id64") else {
            continue;
        };
        let id = id as u64;
        if (syms.space_get_type)(cid, id) == SPACE_TYPE_USER {
            return Some(id);
        }
    }
    None
}

#[cfg(test)]
mod tests {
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
    fn fullscreen_space_is_exempt() {
        assert!(state(4, 12, Some(10)).on_first_desktop());
    }

    #[test]
    fn system_space_is_exempt() {
        assert!(state(2, 13, Some(10)).on_first_desktop());
    }

    #[test]
    fn a_display_with_no_user_desktop_is_allowed() {
        assert!(state(SPACE_TYPE_USER, 14, None).on_first_desktop());
    }
}
