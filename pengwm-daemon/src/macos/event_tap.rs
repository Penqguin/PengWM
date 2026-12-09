use std::ffi::c_void;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use core_foundation_sys::mach_port::{
    CFMachPortCreateRunLoopSource, CFMachPortInvalidate, CFMachPortRef,
};
use core_foundation_sys::runloop::{
    kCFRunLoopCommonModes, CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRef,
    CFRunLoopRemoveSource, CFRunLoopSourceRef,
};

use crate::event_loop::DaemonEvent;
use crate::key_dispatch::{KeyDecision, KeyDispatcher};
use crate::macos::cf::CFRef;

type CGEventRef = *mut c_void;
type CGEventTapProxy = *mut c_void;
type CGEventMask = u64;

#[allow(non_upper_case_globals)]
const kCGEventLeftMouseDown: u32 = 1;
#[allow(non_upper_case_globals)]
const kCGEventKeyDown: u32 = 10;
#[allow(non_upper_case_globals)]
const kCGEventKeyUp: u32 = 11;
#[allow(non_upper_case_globals)]
const kCGSessionEventTap: u32 = 1;
#[allow(non_upper_case_globals)]
const kCGHeadInsertEventTap: u32 = 0;
#[allow(non_upper_case_globals)]
const kCGEventTapOptionDefault: u32 = 0;
#[allow(non_upper_case_globals)]
const kCGEventTapOptionListenOnly: u32 = 1;
#[allow(non_upper_case_globals)]
const kCGEventTapDisabledByTimeout: u32 = 0xFFFF_FFFE;
#[allow(non_upper_case_globals)]
const kCGEventTapDisabledByUserInput: u32 = 0xFFFF_FFFF;

#[allow(non_upper_case_globals)]
const kCGKeyboardEventKeycode: u32 = 9;
#[allow(non_upper_case_globals)]
const kCGKeyboardEventAutorepeat: u32 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

trait TapContext {
    fn set_tap(&mut self, tap: CFMachPortRef);
}

struct TapHandle<C> {
    tap: CFRef<CFMachPortRef>,
    source: CFRef<CFRunLoopSourceRef>,
    run_loop: CFRef<CFRunLoopRef>,
    ctx: *mut C,
}

impl<C> Drop for TapHandle<C> {
    fn drop(&mut self) {
        // The callback runs only on this thread via this source. Detach and
        // invalidate it before reclaiming the box passed to Core Graphics.
        unsafe {
            CFRunLoopRemoveSource(
                self.run_loop.ptr(),
                self.source.ptr(),
                kCFRunLoopCommonModes,
            );
            CFMachPortInvalidate(self.tap.ptr());
            drop(Box::from_raw(self.ctx));
        }
    }
}

unsafe fn create_tap_handle<C: TapContext>(
    options: u32,
    event_mask: CGEventMask,
    callback: unsafe extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef,
    ctx_value: C,
) -> Option<TapHandle<C>> {
    let ctx = Box::into_raw(Box::new(ctx_value));
    let Some(tap) = CFRef::from_create(CGEventTapCreate(
        kCGSessionEventTap,
        kCGHeadInsertEventTap,
        options,
        event_mask,
        Some(callback),
        ctx.cast(),
    )) else {
        drop(Box::from_raw(ctx));
        return None;
    };

    let Some(source) = CFRef::from_create(CFMachPortCreateRunLoopSource(
        std::ptr::null(),
        tap.ptr(),
        0,
    )) else {
        CFMachPortInvalidate(tap.ptr());
        drop(Box::from_raw(ctx));
        log::error!("Failed to create CFRunLoopSource from event tap");
        return None;
    };

    let Some(run_loop) = CFRef::from_get(CFRunLoopGetCurrent()) else {
        CFMachPortInvalidate(tap.ptr());
        drop(Box::from_raw(ctx));
        log::error!("Failed to retain current CFRunLoop for event tap");
        return None;
    };

    (*ctx).set_tap(tap.ptr());
    CFRunLoopAddSource(run_loop.ptr(), source.ptr(), kCFRunLoopCommonModes);

    Some(TapHandle {
        tap,
        source,
        run_loop,
        ctx,
    })
}

/// Keeps the callback context alive until the source is detached. The raw
/// pointers keep this guard on the thread that owns the run loop.
pub struct EventTap(#[allow(dead_code)] TapHandle<Context>);

/// Passive listen-only left mouse-down tap on the main `CFRunLoop`.
pub struct ClickTap(#[allow(dead_code)] TapHandle<ClickContext>);

pub fn start(
    event_tx: mpsc::SyncSender<DaemonEvent>,
    dispatcher: Arc<Mutex<KeyDispatcher>>,
) -> Option<EventTap> {
    let ctx = Context {
        event_tx,
        dispatcher: Arc::clone(&dispatcher),
        tap: std::ptr::null_mut(),
        escape_state: DropdownEscapeState::default(),
    };
    let event_mask = CGEventMaskBit(kCGEventKeyDown) | CGEventMaskBit(kCGEventKeyUp);
    let handle = unsafe {
        create_tap_handle(
            kCGEventTapOptionDefault, // active filter: returning NULL swallows the event
            event_mask,
            event_tap_callback,
            ctx,
        )
    };
    let Some(handle) = handle else {
        log::error!("Failed to create CGEventTap — check Accessibility permissions.");
        eprintln!("✗ Failed to create global keybind tap (CGEventTap).");
        eprintln!("  Keybind interception won't work. CLI commands via `pengwm` will still work.");
        eprintln!();
        eprintln!("  To fix this, add pengwm to:");
        eprintln!("    System Settings → Privacy & Security → Accessibility");
        eprintln!();

        // Show the system permission prompt so the user can add the daemon.
        super::ax_element::request_trusted_access();
        return None;
    };

    eprintln!("✓ Global keybind tap active (Alt+h/j/k/l, arrows, etc.)");
    log::info!("CGEventTap started successfully");
    Some(EventTap(handle))
}

/// Start a passive `ListenOnly` tap for left mouse-down events on the current
/// `CFRunLoop`. Zero new threads; callback performs no allocations or syscalls.
pub fn start_click_observer(event_tx: mpsc::SyncSender<DaemonEvent>) -> Option<ClickTap> {
    let ctx = ClickContext {
        event_tx,
        tap: std::ptr::null_mut(),
    };
    let event_mask = CGEventMaskBit(kCGEventLeftMouseDown);
    let handle = unsafe {
        create_tap_handle(
            kCGEventTapOptionListenOnly,
            event_mask,
            click_tap_callback,
            ctx,
        )
    };
    if handle.is_none() {
        log::warn!("Failed to create passive click-intent CGEventTap");
        return None;
    }
    log::info!("Passive click-intent CGEventTap started");
    handle.map(ClickTap)
}

#[derive(Debug, Default)]
struct DropdownEscapeState {
    swallowing_escape_up: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscapeOutcome {
    Pass,
    SwallowOnly,
    DismissAndSwallow,
}

impl DropdownEscapeState {
    fn on_event(
        &mut self,
        etype: u32,
        keycode: u16,
        flags: u64,
        is_repeat: bool,
        dropdown_open: bool,
    ) -> EscapeOutcome {
        if etype == kCGEventKeyUp {
            if keycode == 0x35 && self.swallowing_escape_up {
                self.swallowing_escape_up = false;
                return EscapeOutcome::SwallowOnly;
            }
            return EscapeOutcome::Pass;
        }
        if etype == kCGEventKeyDown
            && crate::key_dispatch::is_bare_escape(keycode, flags)
            && (dropdown_open || (is_repeat && self.swallowing_escape_up))
        {
            self.swallowing_escape_up = true;
            if !is_repeat && dropdown_open {
                return EscapeOutcome::DismissAndSwallow;
            }
            return EscapeOutcome::SwallowOnly;
        }
        EscapeOutcome::Pass
    }
}

struct Context {
    event_tx: mpsc::SyncSender<DaemonEvent>,
    dispatcher: Arc<Mutex<KeyDispatcher>>,
    tap: CFMachPortRef,
    escape_state: DropdownEscapeState,
}

impl TapContext for Context {
    fn set_tap(&mut self, tap: CFMachPortRef) {
        self.tap = tap;
    }
}

struct ClickContext {
    event_tx: mpsc::SyncSender<DaemonEvent>,
    tap: CFMachPortRef,
}

impl TapContext for ClickContext {
    fn set_tap(&mut self, tap: CFMachPortRef) {
        self.tap = tap;
    }
}

unsafe extern "C" fn click_tap_callback(
    _proxy: CGEventTapProxy,
    etype: u32,
    event: CGEventRef,
    refcon: *mut c_void,
) -> CGEventRef {
    let ctx = &*refcon.cast::<ClickContext>();
    if etype == kCGEventTapDisabledByTimeout || etype == kCGEventTapDisabledByUserInput {
        CGEventTapEnable(ctx.tap, true);
        return event;
    }
    if etype == kCGEventLeftMouseDown {
        let point = CGEventGetLocation(event);
        if ctx
            .event_tx
            .try_send(DaemonEvent::MouseClicked(point.x, point.y))
            .is_ok()
        {
            crate::ui::wake_main_loop();
        }
    }
    event
}

unsafe extern "C" fn event_tap_callback(
    _proxy: CGEventTapProxy,
    etype: u32,
    event: CGEventRef,
    refcon: *mut c_void,
) -> CGEventRef {
    let ctx = &mut *refcon.cast::<Context>();
    // Active taps are auto-disabled by the OS on timeout or user input changes.
    // Re-enable fail-open so keybinds keep working.
    if etype == kCGEventTapDisabledByTimeout || etype == kCGEventTapDisabledByUserInput {
        CGEventTapEnable(ctx.tap, true);
        return event;
    }

    let keycode = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode) as u16;
    let flags = CGEventGetFlags(event);
    let is_repeat = CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat) != 0;

    match ctx.escape_state.on_event(
        etype,
        keycode,
        flags,
        is_repeat,
        crate::macos::menubar::is_open(),
    ) {
        EscapeOutcome::DismissAndSwallow => {
            if let Ok(mut dispatcher) = ctx.dispatcher.lock() {
                dispatcher.cancel_prefix();
            }
            crate::macos::menubar::dismiss_from_event_tap(crate::macos::menubar::open_generation());
            return std::ptr::null_mut();
        }
        EscapeOutcome::SwallowOnly => {
            if etype == kCGEventKeyDown {
                if let Ok(mut dispatcher) = ctx.dispatcher.lock() {
                    dispatcher.cancel_prefix();
                }
            }
            return std::ptr::null_mut();
        }
        EscapeOutcome::Pass => {
            if etype != kCGEventKeyDown {
                return event;
            }
        }
    }

    log::debug!(
        "[tap] keydown keycode={:#04x} flags={:#x} repeat={}",
        keycode,
        flags,
        is_repeat
    );

    let decision = {
        let mut dispatcher = match ctx.dispatcher.lock() {
            Ok(guard) => guard,
            Err(_) => return event, // fail-open: never block input on lock failure
        };
        dispatcher.on_keydown(keycode, flags, is_repeat, Instant::now())
    };

    match decision {
        KeyDecision::Pass => event,
        KeyDecision::Swallow => std::ptr::null_mut(),
        KeyDecision::Dispatch(command) => {
            log::debug!(
                "Keybind matched: keycode={}, command={:?}",
                keycode,
                command
            );
            // Fail open if the daemon can't receive the command.
            if ctx
                .event_tx
                .try_send(DaemonEvent::Command(command, None))
                .is_ok()
            {
                crate::ui::wake_main_loop();
                std::ptr::null_mut()
            } else {
                event
            }
        }
    }
}

#[allow(non_snake_case)]
fn CGEventMaskBit(event_type: u32) -> CGEventMask {
    1 << event_type
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: CGEventMask,
        callback: Option<
            unsafe extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef,
        >,
        refcon: *mut c_void,
    ) -> CFMachPortRef;

    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventGetFlags(event: CGEventRef) -> CGEventFlags;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
}

type CGEventFlags = u64;

#[cfg(test)]
#[path = "tests/event_tap.rs"]
mod tests;
