use std::ffi::c_void;
use std::ptr;

use accessibility_sys::*;
use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation_sys::base::{CFGetTypeID, CFTypeRef};
use core_foundation_sys::dictionary::{
    kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFDictionaryCreate,
    CFDictionaryRef,
};
use core_foundation_sys::string::{CFStringGetTypeID, CFStringRef};

use pengwm_core::layout::Rect;
use pengwm_core::tree::WindowId;

use super::cf::{self, intern, CFRef};

pub fn is_process_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// Show the system Accessibility permission prompt dialog.
pub fn request_trusted_access() {
    unsafe {
        let keys = [intern("AXTrustedCheckOptionPrompt") as *const c_void];
        let values = [cf::cf_bool(true)];
        let Some(dict) = CFRef::from_create(CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )) else {
            return;
        };
        let _ = AXIsProcessTrustedWithOptions(dict.ptr() as CFDictionaryRef);
    }
}

/// Upper bound on a single synchronous AX mach RPC. Kept tight (0.25 s) so a
/// stalled app (e.g. Firefox right after wake) cannot hold the main run loop
/// long enough for macOS to disable the `CGEventTap` by timeout.
pub const MESSAGING_TIMEOUT_SECS: f32 = 0.25;

/// Set the process-wide default AX messaging timeout. Elements without
/// their own value inherit it, which covers the window elements handed to
/// us inside `kAXWindows` arrays as well as the app elements we create.
/// Belt and braces with `apply_messaging_timeout` on the hot paths.
pub fn set_global_messaging_timeout(seconds: f32) {
    unsafe {
        let system_wide = CFRef::from_create(AXUIElementCreateSystemWide());
        let Some(system_wide) = system_wide else {
            log::warn!(
                "AXUIElementCreateSystemWide returned null — AX calls keep the system default timeout"
            );
            return;
        };
        let err = AXUIElementSetMessagingTimeout(system_wide.ptr(), seconds);
        if err == kAXErrorSuccess {
            log::info!("AX messaging timeout set to {}s", seconds);
        } else {
            log::warn!(
                "AXUIElementSetMessagingTimeout(system-wide, {}s) failed: {}",
                seconds,
                error_string(err)
            );
        }
    }
}

/// Apply the daemon's messaging timeout to one element.
///
/// # Safety
/// `element` must be a valid, retained `AXUIElementRef` (null is a no-op).
pub unsafe fn apply_messaging_timeout(element: AXUIElementRef) {
    if element.is_null() {
        return;
    }
    let err = AXUIElementSetMessagingTimeout(element, MESSAGING_TIMEOUT_SECS);
    if err != kAXErrorSuccess {
        log::debug!(
            "AXUIElementSetMessagingTimeout({}s) failed: {}",
            MESSAGING_TIMEOUT_SECS,
            error_string(err)
        );
    }
}

/// Create an app-level AX element with the messaging timeout already
/// applied. The single seam for app elements, so no call site can
/// silently inherit the system default. The `CFRef` owns the +1 —
/// releasing is per-scope by construction, never a caller duty.
///
/// # Safety
/// `pid` must reference a running process.
pub unsafe fn create_app_element(pid: i32) -> Option<CFRef<AXUIElementRef>> {
    let app = CFRef::from_create(AXUIElementCreateApplication(pid))?;
    apply_messaging_timeout(app.ptr());
    Some(app)
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn _AXUIElementGetWindow(element: AXUIElementRef, window_id: *mut u32) -> AXError;
}

/// # Safety
///
/// `element` must be a valid, retained `AXUIElementRef`. The caller is responsible for
/// ensuring the element remains valid for the duration of the call.
pub unsafe fn ax_window_id_from_element(element: AXUIElementRef) -> Option<WindowId> {
    let mut wid: u32 = 0;
    if _AXUIElementGetWindow(element, &mut wid) == kAXErrorSuccess {
        Some(wid as WindowId)
    } else {
        None
    }
}

unsafe fn copy_attribute(
    element: AXUIElementRef,
    attribute: &'static str,
) -> Result<CFRef<CFTypeRef>, AXError> {
    let name = intern(attribute);
    let mut raw: CFTypeRef = ptr::null();
    let err = AXUIElementCopyAttributeValue(element, name, &mut raw);
    if err != kAXErrorSuccess {
        return Err(err);
    }
    CFRef::from_create(raw).ok_or(kAXErrorFailure)
}

unsafe fn set_ax_value_raw<T>(
    element: AXUIElementRef,
    attribute: &'static str,
    value_type: AXValueType,
    mut value: T,
    label: &str,
) -> Result<(), String> {
    let name = intern(attribute);
    let Some(ax_value) = CFRef::from_create(AXValueCreate(
        value_type,
        (&mut value as *mut T).cast::<c_void>(),
    )) else {
        return Err(format!("AXValueCreate failed for {label}"));
    };
    let err = AXUIElementSetAttributeValue(element, name, ax_value.ptr() as CFTypeRef);
    if err != kAXErrorSuccess {
        return Err(format!(
            "AXUIElementSetAttributeValue {label} error: {}",
            error_string(err)
        ));
    }
    Ok(())
}

/// # Safety
/// `element` must be a valid, retained `AXUIElementRef`.
pub unsafe fn set_window_position_raw(
    element: AXUIElementRef,
    x: f64,
    y: f64,
) -> Result<(), String> {
    set_ax_value_raw(
        element,
        kAXPositionAttribute,
        kAXValueTypeCGPoint,
        CGPoint { x, y },
        "position",
    )
}

/// # Safety
/// `element` must be a valid, retained `AXUIElementRef`.
pub unsafe fn set_window_size_raw(
    element: AXUIElementRef,
    width: f64,
    height: f64,
) -> Result<(), String> {
    set_ax_value_raw(
        element,
        kAXSizeAttribute,
        kAXValueTypeCGSize,
        CGSize { width, height },
        "size",
    )
}

/// # Safety
/// `element` must be a valid, retained `AXUIElementRef`.
pub unsafe fn get_window_rect(element: AXUIElementRef) -> Option<Rect> {
    let pos_val = copy_attribute(element, kAXPositionAttribute).ok()?;
    let size_val = copy_attribute(element, kAXSizeAttribute).ok()?;

    let mut point = CGPoint { x: 0.0, y: 0.0 };
    let mut size = CGSize {
        width: 0.0,
        height: 0.0,
    };
    let pos_ok = AXValueGetValue(
        pos_val.ptr() as AXValueRef,
        kAXValueTypeCGPoint,
        (&mut point as *mut CGPoint).cast::<c_void>(),
    );
    let size_ok = AXValueGetValue(
        size_val.ptr() as AXValueRef,
        kAXValueTypeCGSize,
        (&mut size as *mut CGSize).cast::<c_void>(),
    );
    if !pos_ok || !size_ok {
        return None;
    }

    Some(Rect {
        x: point.x,
        y: point.y,
        width: size.width,
        height: size.height,
    })
}

/// Activate the owning application so its windows come to the front.
fn activate_app(pid: i32) -> bool {
    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
    objc2::rc::autoreleasepool(|_pool| {
        match NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            Some(app) => {
                app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows)
            }
            None => false,
        }
    })
}

/// # Safety
///
/// `element` must be a valid, retained `AXUIElementRef`. If `app` is `Some`,
/// it must be a valid, retained application `AXUIElementRef` for `pid`.
pub unsafe fn focus_window_with_app(
    element: AXUIElementRef,
    app: Option<AXUIElementRef>,
    pid: i32,
) {
    // i3 principle: focus the container, not the application. Blanket
    // `activate_app` re-raises every window of the process — on a
    // workspace swap whose old side holds windows of the same app, that
    // can pull the *hidden* workspace's parked window forward and have
    // macOS report it as focused. Only activate the app when it is not
    // already frontmost (dedup: a re-focus of the frontmost app is a
    // window-level operation only); the AXRaise below then selects the
    // single window.
    if frontmost_pid() != Some(pid) {
        activate_app(pid);
    }

    let raise_name = intern(kAXRaiseAction);
    AXUIElementPerformAction(element, raise_name);

    let main_name = intern(kAXMainAttribute);
    AXUIElementSetAttributeValue(element, main_name, cf::cf_bool(true));

    let focused_name = intern(kAXFocusedWindowAttribute);
    if let Some(app) = app {
        AXUIElementSetAttributeValue(app, focused_name, element as CFTypeRef);
    } else if let Some(app) = create_app_element(pid) {
        AXUIElementSetAttributeValue(app.ptr(), focused_name, element as CFTypeRef);
    }
}

/// # Safety
///
/// `element` must be a valid, retained `AXUIElementRef`. The caller must ensure the
/// element is valid for the duration of the call and that `pid` references a running
/// process with Accessibility permissions.
pub unsafe fn focus_window(element: AXUIElementRef, pid: i32) {
    focus_window_with_app(element, None, pid);
}

unsafe fn decode_cf_string<'a>(
    s: Option<CFStringRef>,
    buf: &'a mut [u8; 128],
    owned: &'a mut Option<String>,
) -> Option<&'a str> {
    s.and_then(|ptr| cf::cf_string_as_utf8_or_owned(ptr, buf, owned))
}

/// Classify borrowed `CFStringRef` role/subrole attributes via a stack buffer.
///
/// # Safety
/// Any `Some(ptr)` must be a valid `CFStringRef`.
#[cfg(test)]
pub unsafe fn classify_cf_strings(
    role: Option<CFStringRef>,
    subrole: Option<CFStringRef>,
) -> crate::adapter::WindowClass {
    let mut role_buf = [0u8; 128];
    let mut role_owned = None;
    let role_str = decode_cf_string(role, &mut role_buf, &mut role_owned);
    if role_str != Some(crate::adapter::AX_WINDOW_ROLE) {
        return crate::adapter::WindowClass::classify_window(role_str, None);
    }
    let mut subrole_buf = [0u8; 128];
    let mut subrole_owned = None;
    let subrole_str = decode_cf_string(subrole, &mut subrole_buf, &mut subrole_owned);
    crate::adapter::WindowClass::classify_window(role_str, subrole_str)
}

/// # Safety
/// `element` must be a valid, retained `AXUIElementRef`.
pub unsafe fn classify(element: AXUIElementRef) -> crate::adapter::WindowClass {
    let role_ref = string_attribute_ref(element, kAXRoleAttribute);
    let mut role_buf = [0u8; 128];
    let mut role_owned = None;
    let role_str = decode_cf_string(
        role_ref.as_ref().map(|r| r.ptr() as CFStringRef),
        &mut role_buf,
        &mut role_owned,
    );
    if role_str != Some(crate::adapter::AX_WINDOW_ROLE) {
        return crate::adapter::WindowClass::classify_window(role_str, None);
    }
    let subrole_ref = string_attribute_ref(element, kAXSubroleAttribute);
    let mut subrole_buf = [0u8; 128];
    let mut subrole_owned = None;
    let subrole_str = decode_cf_string(
        subrole_ref.as_ref().map(|s| s.ptr() as CFStringRef),
        &mut subrole_buf,
        &mut subrole_owned,
    );
    crate::adapter::WindowClass::classify_window(role_str, subrole_str)
}

/// Classify an element and apply the CG window-level overlay gate (ADR-0002).
///
/// # Safety
/// `element` must be a valid, retained `AXUIElementRef`.
pub(crate) unsafe fn classify_with_level_gate(
    element: AXUIElementRef,
    window_id: WindowId,
) -> crate::adapter::WindowClass {
    let classified = classify(element);
    if !classified.is_manageable() {
        return classified;
    }
    crate::adapter::WindowClass::apply_level_gate(
        classified,
        super::cg_window_level::window_level(window_id),
    )
}

/// Read the focused (or, as fallback, main) window ID from an existing
/// app-level `AXUIElementRef`. Falls back from `kAXFocusedWindowAttribute` to
/// `kAXMainWindowAttribute` because Gecko/Chromium/AppKit apps can omit
/// `AXFocusedWindow` transiently during activation while `AXMainWindow` is valid.
///
/// # Safety
/// `app` must be a valid, retained application `AXUIElementRef`.
pub unsafe fn focused_window_for_app_element(app: AXUIElementRef) -> Option<WindowId> {
    for attr_name in [kAXFocusedWindowAttribute, kAXMainWindowAttribute] {
        let value = match copy_attribute(app, attr_name) {
            Ok(v) => v,
            Err(err) => {
                log::debug!(
                    "focused_window_for_app_element: {} failed: {}",
                    attr_name,
                    error_string(err)
                );
                continue;
            }
        };
        let wid = ax_window_id_from_element(value.ptr() as AXUIElementRef);
        // If `kAXFocusedWindowAttribute` succeeded with a non-null element
        // whose window id is None (e.g., Finder's desktop scroll/group
        // element), do not fall back to `kAXMainWindowAttribute`.
        if wid.is_some() || attr_name == kAXFocusedWindowAttribute {
            return wid;
        }
    }
    None
}

/// # Safety
/// `pid` must reference a valid running process.
pub unsafe fn focused_window_for_pid(pid: i32) -> Option<WindowId> {
    let app = create_app_element(pid)?;
    focused_window_for_app_element(app.ptr())
}

pub fn frontmost_pid() -> Option<i32> {
    use objc2_app_kit::NSWorkspace;
    objc2::rc::autoreleasepool(|_pool| {
        let ws = NSWorkspace::sharedWorkspace();
        ws.frontmostApplication().map(|app| app.processIdentifier())
    })
}

unsafe fn collect_windows_for_app_element(
    app: AXUIElementRef,
    apply_timeout: bool,
) -> Option<Vec<(CFRef<AXUIElementRef>, WindowId)>> {
    let windows_array = copy_attribute(app, kAXWindowsAttribute).ok()?;
    let array_ref = windows_array.ptr() as CFArrayRef;

    let count = CFArrayGetCount(array_ref);
    let mut result = Vec::new();
    for i in 0..count {
        let elem = CFArrayGetValueAtIndex(array_ref, i) as AXUIElementRef;
        if elem.is_null() {
            continue;
        }
        if let Some(window_id) = ax_window_id_from_element(elem) {
            // Get-rule borrow from the array — retain it into ownership.
            let Some(elem) = CFRef::from_get(elem) else {
                continue;
            };
            if apply_timeout {
                apply_messaging_timeout(elem.ptr());
            }
            result.push((elem, window_id));
        }
    }

    Some(result)
}

/// Poll an existing app element's windows through AX. Reuses the caller's
/// memoized app element to avoid recreating an `AXUIElementRef` per poll.
///
/// # Safety
///
/// `app` must be a valid, retained application `AXUIElementRef` with
/// Accessibility permissions.
pub unsafe fn windows_for_app_element(
    app: AXUIElementRef,
) -> Option<Vec<(CFRef<AXUIElementRef>, WindowId)>> {
    collect_windows_for_app_element(app, true)
}

/// Like [`windows_for_app_element`], without calling
/// `AXUIElementSetMessagingTimeout` on every element. Callers that keep cached
/// elements in place (the 2 s sweep) apply the timeout only to uncached or
/// stale elements.
///
/// # Safety
///
/// `app` must be a valid, retained application `AXUIElementRef` with
/// Accessibility permissions.
pub unsafe fn windows_for_app_element_raw(
    app: AXUIElementRef,
) -> Option<Vec<(CFRef<AXUIElementRef>, WindowId)>> {
    collect_windows_for_app_element(app, false)
}

/// Poll an app's windows through AX (`None` when the app element cannot be
/// created or `AXWindows` errors; `Some` for an answered listing, empty included).
///
/// # Safety
/// `pid` must reference a valid running process.
pub unsafe fn windows_for_pid(pid: i32) -> Option<Vec<(CFRef<AXUIElementRef>, WindowId)>> {
    let app = create_app_element(pid)?;
    windows_for_app_element(app.ptr())
}

/// # Safety
/// `element` must be a valid, retained `AXUIElementRef` representing a window.
pub unsafe fn close_window(element: AXUIElementRef) {
    let close_button = match copy_attribute(element, "AXCloseButton") {
        Ok(btn) => btn,
        Err(err) => {
            log::warn!("close_window: no close button found (err={})", err);
            return;
        }
    };
    let press = intern("AXPress");
    AXUIElementPerformAction(close_button.ptr() as AXUIElementRef, press);
}

/// Bring a window to the front of the stacking order (`AXRaise` action).
/// Popups re-assert it on switch-back reveal so overlays return on top;
/// macOS stacking after un-hide is otherwise unspecified.
/// # Safety
/// `element` must be a valid, retained `AXUIElementRef` representing a window.
pub unsafe fn raise_window(element: AXUIElementRef) {
    let action = intern(kAXRaiseAction);
    AXUIElementPerformAction(element, action);
}

#[repr(C)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
struct CGSize {
    width: f64,
    height: f64,
}

/// App-level attribute assistive tech sets to ask an app for its full
/// accessibility tree. Not in `accessibility_sys`'s constant set.
const ENHANCED_USER_INTERFACE: &str = "AXEnhancedUserInterface";

/// Suspends `AXEnhancedUserInterface` on an app for the guard's lifetime.
///
/// With it on, Chromium- and Gecko-based apps animate every AX frame
/// change instead of applying it, so a tiling write visibly crawls the
/// window into place. `suspend` reads the flag, turns it off only if it
/// was on, and `Drop` restores it — assistive tech such as VoiceOver
/// depends on it, so it must never be left off. When the flag was already
/// off (the normal case) the guard costs one AX read and does nothing else.
///
/// The guard owns a retained `CFRef<AXUIElementRef>` rather than relying on an
/// external single-threaded non-reentrancy invariant, so its reference remains
/// valid even if the per-PID cache is invalidated or evicted while a write is
/// in flight.
pub struct EnhancedUiGuard {
    element: Option<CFRef<AXUIElementRef>>,
    was_enabled: bool,
}

impl EnhancedUiGuard {
    pub fn inactive() -> Self {
        Self {
            element: None,
            was_enabled: false,
        }
    }

    /// # Safety
    /// `element` must wrap a valid, retained `AXUIElementRef`.
    pub unsafe fn suspend(element: CFRef<AXUIElementRef>) -> Self {
        let was_enabled = bool_attribute(element.ptr(), ENHANCED_USER_INTERFACE);
        if was_enabled {
            set_bool_attribute(element.ptr(), ENHANCED_USER_INTERFACE, false);
        }
        Self {
            element: was_enabled.then_some(element),
            was_enabled,
        }
    }

    /// Whether the app had enhanced UI on when the guard was taken.
    pub fn was_enabled(&self) -> bool {
        self.was_enabled
    }
}

impl Drop for EnhancedUiGuard {
    fn drop(&mut self) {
        if let (true, Some(element)) = (self.was_enabled, self.element.as_ref()) {
            unsafe { set_bool_attribute(element.ptr(), ENHANCED_USER_INTERFACE, true) };
        }
    }
}

/// # Safety
/// `element` must be a valid, retained `AXUIElementRef`.
unsafe fn set_bool_attribute(element: AXUIElementRef, attribute: &'static str, value: bool) {
    let name = intern(attribute);
    let err = AXUIElementSetAttributeValue(element, name, cf::cf_bool(value));
    if err != kAXErrorSuccess {
        log::debug!("set {}={} failed: {}", attribute, value, error_string(err));
    }
}

/// Whether `attribute` is settable on `element` (defaults to `true` when unreadable).
///
/// # Safety
/// `element` must be a valid, retained `AXUIElementRef`.
pub unsafe fn is_attribute_settable(element: AXUIElementRef, attribute: &'static str) -> bool {
    let name = intern(attribute);
    let mut settable: std::ffi::c_uchar = 0;
    let err = AXUIElementIsAttributeSettable(element, name, &mut settable);
    if err != kAXErrorSuccess {
        return true;
    }
    settable != 0
}

unsafe fn string_attribute_ref(
    element: AXUIElementRef,
    attribute: &'static str,
) -> Option<CFRef<CFTypeRef>> {
    let value = copy_attribute(element, attribute).ok()?;
    (CFGetTypeID(value.ptr()) == CFStringGetTypeID()).then_some(value)
}

/// # Safety
/// `element` must be a valid, retained `AXUIElementRef`.
pub unsafe fn string_attribute(element: AXUIElementRef, attribute: &'static str) -> Option<String> {
    let value = string_attribute_ref(element, attribute)?;
    cf::cf_string_to_string(value.ptr() as CFStringRef)
}

/// # Safety
/// `element` must be a valid, retained `AXUIElementRef`.
pub unsafe fn bool_attribute(element: AXUIElementRef, attribute: &'static str) -> bool {
    copy_attribute(element, attribute)
        .ok()
        .is_some_and(|value| cf::is_cf_true(value.ptr()))
}

#[cfg(test)]
#[path = "tests/ax_element.rs"]
mod tests;
