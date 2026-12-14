//! Dropdown open-state tracking, click hit-guard, and outside-click/space/screen
//! dismissal monitors.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplicationDidChangeScreenParametersNotification, NSEvent, NSEventMask, NSWindow,
    NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSRect};

use super::{dismiss_on_main, rect2d_from_ns, DropdownPanel};
use crate::macos::{cf, menubar_layout as layout};

const CLOSE_GRACE_MS: u128 = 250;
const MONITOR_REOPEN_DEDUPE_MS: u128 = 150;
const MONITOR_REOPEN_EVENT_TS_EPSILON: f64 = 0.05;

#[derive(Debug, Default, Clone, Copy)]
struct DropdownHitGuard {
    open_rect: Option<layout::Rect2D>,
    closing_click: Option<(layout::Rect2D, Instant)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DismissCause {
    DropdownClick,
    Other,
}

pub(super) static DROPDOWN_OPEN: AtomicBool = AtomicBool::new(false);
static OPEN_GENERATION: AtomicU64 = AtomicU64::new(0);
static PENDING_DISMISS_GEN: AtomicU64 = AtomicU64::new(0);
static HIT_GUARD: Mutex<DropdownHitGuard> = Mutex::new(DropdownHitGuard {
    open_rect: None,
    closing_click: None,
});
static LAST_MONITOR_DISMISS: Mutex<Option<(f64, Instant)>> = Mutex::new(None);

pub(super) fn next_generation() -> u64 {
    OPEN_GENERATION.fetch_add(1, Ordering::AcqRel) + 1
}

fn record_monitor_dismiss(event_timestamp: f64) {
    if let Ok(mut slot) = LAST_MONITOR_DISMISS.lock() {
        *slot = Some((event_timestamp, Instant::now()));
    }
}

pub(super) fn clear_monitor_dismiss() {
    if let Ok(mut slot) = LAST_MONITOR_DISMISS.lock() {
        *slot = None;
    }
}

pub(super) fn take_should_suppress_reopen(current_event_ts: Option<f64>) -> bool {
    let last = LAST_MONITOR_DISMISS.lock().ok().and_then(|mut s| s.take());
    last.is_some_and(|(dismissed_ts, at)| {
        current_event_ts
            .is_some_and(|ts| (ts - dismissed_ts).abs() <= MONITOR_REOPEN_EVENT_TS_EPSILON)
            || at.elapsed().as_millis() <= MONITOR_REOPEN_DEDUPE_MS
    })
}

/// Returns whether the CPU-drawn menubar dropdown is currently open.
pub fn is_open() -> bool {
    DROPDOWN_OPEN.load(Ordering::Acquire)
}

/// Returns the monotonically increasing generation token of the current dropdown session.
pub fn open_generation() -> u64 {
    OPEN_GENERATION.load(Ordering::Acquire)
}

/// Returns `true` when `(x, y)` in CoreGraphics coordinates lies inside the
/// currently open dropdown or inside a dropdown that was just closed by a row click.
pub fn contains_recent_dropdown_point(x: f64, y: f64) -> bool {
    let open = is_open();
    HIT_GUARD.lock().ok().is_some_and(|guard| {
        if open && guard.open_rect.is_some_and(|rect| rect.contains(x, y)) {
            return true;
        }
        guard.closing_click.is_some_and(|(rect, at)| {
            at.elapsed().as_millis() <= CLOSE_GRACE_MS && rect.contains(x, y)
        })
    })
}

extern "C" fn dismiss_generation_trampoline(_: *mut core::ffi::c_void) {
    let target_gen = PENDING_DISMISS_GEN.load(Ordering::Acquire);
    dismiss_on_main(DismissCause::Other, Some(target_gen));
}

extern "C" fn dismiss_any_trampoline(_: *mut core::ffi::c_void) {
    dismiss_on_main(DismissCause::Other, None);
}

fn dismiss_any() {
    if MainThreadMarker::new().is_some() {
        dismiss_on_main(DismissCause::Other, None);
    } else {
        cf::dispatch_main_async(dismiss_any_trampoline);
    }
}

/// Schedules dropdown dismissal for `generation` onto the main queue
/// (safe to call from the `CGEventTap` callback).
pub fn dismiss_from_event_tap(generation: u64) {
    PENDING_DISMISS_GEN.store(generation, Ordering::Release);
    cf::dispatch_main_async(dismiss_generation_trampoline);
}

fn rect_to_cg(frame: NSRect, primary_height: f64) -> layout::Rect2D {
    layout::appkit_to_cg_rect(rect2d_from_ns(frame), primary_height)
}

pub(super) fn set_open_rect(frame: NSRect, primary_height: f64) {
    if let Ok(mut guard) = HIT_GUARD.lock() {
        guard.open_rect = Some(rect_to_cg(frame, primary_height));
        guard.closing_click = None;
    }
}

pub(super) fn stamp_closing_click_rect(frame: NSRect, primary_height: f64) {
    if let Ok(mut guard) = HIT_GUARD.lock() {
        guard.open_rect = None;
        guard.closing_click = Some((rect_to_cg(frame, primary_height), Instant::now()));
    }
}

pub(super) fn clear_hit_guard() {
    if let Ok(mut guard) = HIT_GUARD.lock() {
        guard.open_rect = None;
        guard.closing_click = None;
    }
}

pub(super) struct OpenDropdown {
    pub(super) generation: u64,
    pub(super) panel: Retained<DropdownPanel>,
    global_monitor: Option<Retained<AnyObject>>,
    local_monitor: Option<Retained<AnyObject>>,
    space_observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    screen_observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    closed: bool,
}

impl OpenDropdown {
    pub(super) fn teardown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if let Some(monitor) = self.global_monitor.take() {
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        if let Some(monitor) = self.local_monitor.take() {
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        if let Some(observer) = self.space_observer.take() {
            let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
            unsafe { ws_center.removeObserver(observer.as_ref()) };
        }
        if let Some(observer) = self.screen_observer.take() {
            let default_center = NSNotificationCenter::defaultCenter();
            unsafe { default_center.removeObserver(observer.as_ref()) };
        }
        self.panel.orderOut(None);
        self.panel.close();
    }
}

impl Drop for OpenDropdown {
    fn drop(&mut self) {
        if !self.closed {
            autoreleasepool(|_| {
                self.teardown();
            });
        }
    }
}

pub(super) fn install_dismiss_monitors(
    mtm: MainThreadMarker,
    generation: u64,
    panel: Retained<DropdownPanel>,
    button_window: &NSWindow,
    button_screen_rect: layout::Rect2D,
) -> OpenDropdown {
    let click_mask =
        NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;

    let global_block = RcBlock::new(move |event_ptr: NonNull<NSEvent>| {
        let event = unsafe { event_ptr.as_ref() };
        let loc = NSEvent::mouseLocation();
        // Let `toggleDropdown:` handle clicks directly on the status bar icon so
        // a second click cleanly closes instead of close-then-reopen.
        if button_screen_rect.contains(loc.x, loc.y) {
            return;
        }
        record_monitor_dismiss(event.timestamp());
        dismiss_any();
    });
    let global_monitor =
        NSEvent::addGlobalMonitorForEventsMatchingMask_handler(click_mask, &global_block);

    let dropdown_addr = Retained::as_ptr(&panel) as usize;
    let button_addr = (button_window as *const NSWindow) as usize;
    let local_block = RcBlock::new(move |event_ptr: NonNull<NSEvent>| -> *mut NSEvent {
        let event = unsafe { event_ptr.as_ref() };
        let event_win_addr = event.window(mtm).map(|w| Retained::as_ptr(&w) as usize);
        let loc = NSEvent::mouseLocation();
        if event_win_addr != Some(dropdown_addr)
            && event_win_addr != Some(button_addr)
            && !button_screen_rect.contains(loc.x, loc.y)
        {
            record_monitor_dismiss(event.timestamp());
            dismiss_on_main(DismissCause::Other, None);
        }
        event_ptr.as_ptr()
    });
    // SAFETY: `local_block` always returns the passed `NSEvent` pointer unchanged.
    let local_monitor =
        unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(click_mask, &local_block) };

    let dismiss_note_block = RcBlock::new(|_note: NonNull<NSNotification>| dismiss_any());
    let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
    let space_observer = unsafe {
        ws_center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceActiveSpaceDidChangeNotification),
            None,
            None,
            &dismiss_note_block,
        )
    };

    let default_center = NSNotificationCenter::defaultCenter();
    let screen_observer = unsafe {
        default_center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &dismiss_note_block,
        )
    };

    OpenDropdown {
        generation,
        panel,
        global_monitor,
        local_monitor,
        space_observer: Some(space_observer),
        screen_observer: Some(screen_observer),
        closed: false,
    }
}
