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
use crate::state::PointerDragSignal;

type CGEventRef = *mut c_void;
type CGEventTapProxy = *mut c_void;
type CGEventMask = u64;

#[allow(non_upper_case_globals)]
const kCGEventLeftMouseDown: u32 = 1;
#[allow(non_upper_case_globals)]
const kCGEventLeftMouseUp: u32 = 2;
#[allow(non_upper_case_globals)]
const kCGEventLeftMouseDragged: u32 = 6;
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

struct TapBox<C> {
    tap: CFMachPortRef,
    inner: C,
}

struct TapHandle<C> {
    tap: CFRef<CFMachPortRef>,
    source: CFRef<CFRunLoopSourceRef>,
    run_loop: CFRef<CFRunLoopRef>,
    ctx: *mut TapBox<C>,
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

unsafe fn create_tap_handle<C>(
    options: u32,
    event_mask: CGEventMask,
    callback: unsafe extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef,
    inner: C,
) -> Option<TapHandle<C>> {
    let ctx = Box::into_raw(Box::new(TapBox {
        tap: std::ptr::null_mut(),
        inner,
    }));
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

    (*ctx).tap = tap.ptr();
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

/// Passive listen-only left mouse-down/drag/up tap on the main `CFRunLoop`.
pub struct ClickTap {
    #[allow(dead_code)]
    handle: TapHandle<ClickContext>,
    pointer_signal: Arc<PointerDragSignal>,
}

impl Drop for ClickTap {
    fn drop(&mut self) {
        self.pointer_signal.invalidate();
        self.pointer_signal.set_tap_available(false);
    }
}

pub fn start(
    event_tx: mpsc::SyncSender<DaemonEvent>,
    dispatcher: Arc<Mutex<KeyDispatcher>>,
) -> Option<EventTap> {
    let ctx = Context {
        event_tx,
        dispatcher,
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

/// Start a passive `ListenOnly` tap for left mouse-down/drag/up events on the
/// current `CFRunLoop`. Zero new threads; the callback performs no WindowServer
/// or AX queries, doing only lock-free atomic updates, bounded nonblocking
/// `try_send` enqueueing + main-loop wake (and `CGEventTapEnable` on OS timeout).
pub fn start_click_observer(
    event_tx: mpsc::SyncSender<DaemonEvent>,
    pointer_signal: Arc<PointerDragSignal>,
) -> Option<ClickTap> {
    let ctx = ClickContext {
        event_tx,
        pointer_signal: Arc::clone(&pointer_signal),
    };
    let event_mask = CGEventMaskBit(kCGEventLeftMouseDown)
        | CGEventMaskBit(kCGEventLeftMouseDragged)
        | CGEventMaskBit(kCGEventLeftMouseUp);
    let handle = unsafe {
        create_tap_handle(
            kCGEventTapOptionListenOnly,
            event_mask,
            click_tap_callback,
            ctx,
        )
    };
    let Some(handle) = handle else {
        log::warn!("Failed to create passive click-intent CGEventTap");
        return None;
    };
    pointer_signal.set_tap_available(true);
    log::info!("Passive click-intent CGEventTap started");
    Some(ClickTap {
        handle,
        pointer_signal,
    })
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
    escape_state: DropdownEscapeState,
}

struct ClickContext {
    event_tx: mpsc::SyncSender<DaemonEvent>,
    pointer_signal: Arc<PointerDragSignal>,
}

#[allow(non_upper_case_globals)]
unsafe extern "C" fn click_tap_callback(
    _proxy: CGEventTapProxy,
    etype: u32,
    event: CGEventRef,
    refcon: *mut c_void,
) -> CGEventRef {
    let boxed = &*refcon.cast::<TapBox<ClickContext>>();
    if etype == kCGEventTapDisabledByTimeout || etype == kCGEventTapDisabledByUserInput {
        CGEventTapEnable(boxed.tap, true);
        boxed.inner.pointer_signal.invalidate();
        if boxed
            .inner
            .event_tx
            .try_send(DaemonEvent::MouseDragCancelled)
            .is_ok()
        {
            crate::ui::wake_main_loop();
        }
        return event;
    }
    match etype {
        kCGEventLeftMouseDown => {
            let gen = boxed.inner.pointer_signal.begin_press();
            let point = CGEventGetLocation(event);
            if boxed
                .inner
                .event_tx
                .try_send(DaemonEvent::MouseClicked(point.x, point.y, gen))
                .is_ok()
            {
                crate::ui::wake_main_loop();
            }
        }
        kCGEventLeftMouseDragged => {
            if let Some(gen) = boxed.inner.pointer_signal.mark_dragged() {
                if boxed
                    .inner
                    .event_tx
                    .try_send(DaemonEvent::MouseDragStarted(gen))
                    .is_ok()
                {
                    crate::ui::wake_main_loop();
                }
            }
        }
        kCGEventLeftMouseUp => {
            let gen = boxed.inner.pointer_signal.end_press();
            if boxed
                .inner
                .event_tx
                .try_send(DaemonEvent::MouseReleased(gen))
                .is_ok()
            {
                crate::ui::wake_main_loop();
            }
        }
        _ => {}
    }
    event
}

unsafe extern "C" fn event_tap_callback(
    _proxy: CGEventTapProxy,
    etype: u32,
    event: CGEventRef,
    refcon: *mut c_void,
) -> CGEventRef {
    let boxed = &mut *refcon.cast::<TapBox<Context>>();
    // Active taps are auto-disabled by the OS on timeout or user input changes.
    // Re-enable fail-open so keybinds keep working.
    if etype == kCGEventTapDisabledByTimeout || etype == kCGEventTapDisabledByUserInput {
        CGEventTapEnable(boxed.tap, true);
        return event;
    }
    let ctx = &mut boxed.inner;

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
