use std::cell::{Cell, RefCell};
use std::process::Stdio;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message,
};
use objc2_app_kit::{
    NSApplication, NSApplicationDidChangeScreenParametersNotification, NSBackingStoreType,
    NSBezierPath, NSColor, NSEvent, NSEventMask, NSFont, NSFontAttributeName, NSFontWeightMedium,
    NSForegroundColorAttributeName, NSGraphicsContext, NSImage, NSLineBreakMode,
    NSMutableParagraphStyle, NSPanel, NSParagraphStyleAttributeName, NSScreen, NSStatusBar,
    NSStatusItem, NSStringDrawing, NSTextAlignment, NSTrackingArea, NSTrackingAreaOptions,
    NSVariableStatusItemLength, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
    NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
};
use objc2_foundation::{
    NSAttributedStringKey, NSDictionary, NSNotification, NSNotificationCenter, NSObject, NSPoint,
    NSRect, NSSize, NSString,
};
use pengwm_core::command::{BarState, Command};

use crate::event_loop::DaemonEvent;
use crate::macos::cf;
use crate::macos::menubar_layout as layout;
use crate::update_check::{self, UpdateScheduler, UpdateState};

const CLOSE_GRACE_MS: u128 = 250;
const MONITOR_REOPEN_DEDUPE_MS: u128 = 150;
const MONITOR_REOPEN_EVENT_TS_EPSILON: f64 = 0.05;
const POPUP_MENU_WINDOW_LEVEL: isize = 101;
const COUNT_RESERVED_WIDTH: f64 = 28.0;
const CHECKMARK_RESERVED_WIDTH: f64 = 14.0;
const INLINE_SLOT_GAP: f64 = 4.0;
const SUBITEM_INDENT: f64 = 12.0;
const SEPARATOR_EXTRA_INSET: f64 = 6.0;
const HOVER_CORNER_RADIUS: f64 = 6.0;

#[derive(Debug, Default, Clone, Copy)]
struct DropdownHitGuard {
    open_rect: Option<layout::Rect2D>,
    closing_click: Option<(layout::Rect2D, Instant)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DismissCause {
    DropdownClick,
    Other,
}

static DESIRED_ENABLED: AtomicBool = AtomicBool::new(false);
static DROPDOWN_OPEN: AtomicBool = AtomicBool::new(false);
static OPEN_GENERATION: AtomicU64 = AtomicU64::new(0);
static PENDING_DISMISS_GEN: AtomicU64 = AtomicU64::new(0);
static HIT_GUARD: Mutex<DropdownHitGuard> = Mutex::new(DropdownHitGuard {
    open_rect: None,
    closing_click: None,
});
static LAST_MONITOR_DISMISS: Mutex<Option<(f64, Instant)>> = Mutex::new(None);

fn record_monitor_dismiss(event_timestamp: f64) {
    if let Ok(mut slot) = LAST_MONITOR_DISMISS.lock() {
        *slot = Some((event_timestamp, Instant::now()));
    }
}

fn clear_monitor_dismiss() {
    if let Ok(mut slot) = LAST_MONITOR_DISMISS.lock() {
        *slot = None;
    }
}

fn should_suppress_reopen(current_event_ts: Option<f64>) -> bool {
    LAST_MONITOR_DISMISS
        .lock()
        .ok()
        .and_then(|slot| *slot)
        .is_some_and(|(dismissed_ts, at)| {
            if let Some(ts) = current_event_ts {
                if (ts - dismissed_ts).abs() <= MONITOR_REOPEN_EVENT_TS_EPSILON {
                    return true;
                }
            }
            at.elapsed().as_millis() <= MONITOR_REOPEN_DEDUPE_MS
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

extern "C" fn sync_highlight_trampoline(_: *mut core::ffi::c_void) {
    autoreleasepool(|_| {
        let open = is_open();
        MENUBAR.with(|cell| {
            let Ok(slot) = cell.try_borrow() else {
                return;
            };
            let Some(c) = slot.as_ref() else {
                return;
            };
            let Some(active) = c.active.as_ref() else {
                return;
            };
            if let Some(button) = active.item.button(c.mtm) {
                button.highlight(open);
            }
        });
    });
}

/// Schedules dropdown dismissal for `generation` onto the main queue
/// (safe to call from the `CGEventTap` callback).
pub fn dismiss_from_event_tap(generation: u64) {
    PENDING_DISMISS_GEN.store(generation, Ordering::Release);
    cf::dispatch_main_async(dismiss_generation_trampoline);
}

fn dismiss_any_async() {
    cf::dispatch_main_async(dismiss_any_trampoline);
}

struct TargetIvars {
    state: Arc<Mutex<Option<Arc<BarState>>>>,
    update: UpdateState,
    event_tx: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
    wake: fn(),
    stop: fn(),
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = TargetIvars]
    #[name = "PengwmDropdownTarget"]
    struct DropdownTarget;

    // SAFETY: NSObjectProtocol imposes no runtime requirements.
    unsafe impl NSObjectProtocol for DropdownTarget {}

    impl DropdownTarget {
        // SAFETY: matches `toggleDropdown:` wired to the status bar button's action.
        #[unsafe(method(toggleDropdown:))]
        fn toggle_dropdown(&self, _sender: Option<&AnyObject>) {
            if is_open() {
                clear_monitor_dismiss();
                dismiss_on_main(DismissCause::Other, None);
                return;
            }
            let current_ts = NSApplication::sharedApplication(self.mtm())
                .currentEvent()
                .map(|event| event.timestamp());
            if should_suppress_reopen(current_ts) {
                clear_monitor_dismiss();
                return;
            }
            clear_monitor_dismiss();
            open_dropdown(self);
        }
    }
);

impl DropdownTarget {
    fn new(
        mtm: MainThreadMarker,
        state: Arc<Mutex<Option<Arc<BarState>>>>,
        update: UpdateState,
        event_tx: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
        wake: fn(),
        stop: fn(),
    ) -> Retained<Self> {
        let allocated = Self::alloc(mtm).set_ivars(TargetIvars {
            state,
            update,
            event_tx,
            wake,
            stop,
        });
        // SAFETY: `NSObject -init` initializes the newly allocated instance.
        unsafe { msg_send![super(allocated), init] }
    }

    fn execute_action(&self, action: layout::DropdownAction) {
        let iv = self.ivars();
        match action {
            layout::DropdownAction::OpenAccessibility => {
                log::info!("menubar opening System Settings → Accessibility");
                match std::process::Command::new("/usr/bin/open")
                    .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
                    .spawn()
                {
                    Ok(child) => crate::child_reaper::track(child),
                    Err(e) => log::warn!("opening Accessibility settings failed: {e}"),
                }
            }
            layout::DropdownAction::RunUpdateNow => {
                let bin = std::env::current_exe()
                    .ok()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "pengwm".to_string());
                log::info!("menubar launching {bin} update --yes");
                match std::process::Command::new(bin)
                    .args(["update", "--yes"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(child) => crate::child_reaper::track(child),
                    Err(e) => log::warn!("launching pengwm update failed: {e}"),
                }
            }
            layout::DropdownAction::SkipUpdate => {
                let Some(tag) = iv.update.lock().unwrap().clone() else {
                    return;
                };
                match update_check::write_skipped_tag(&tag) {
                    Ok(()) => {
                        *iv.update.lock().unwrap() = None;
                        log::info!("menubar skipping update {tag} (recorded in skip-update)");
                    }
                    Err(e) => log::warn!("could not record skip for {tag}: {e}"),
                }
            }
            layout::DropdownAction::SwitchWorkspace(id) => {
                log::debug!("menubar switching to workspace {id}");
                let tx = iv.event_tx.lock().unwrap().clone();
                if let Some(tx) = tx {
                    if let Err(e) =
                        tx.try_send(DaemonEvent::Command(Command::Workspace { id }, None))
                    {
                        log::warn!("menubar workspace switch failed: {e}");
                    } else {
                        (iv.wake)();
                    }
                }
            }
            layout::DropdownAction::Quit => {
                log::info!("menubar quit — shutting down PengWM");
                let tx = iv.event_tx.lock().unwrap().clone();
                if let Some(tx) = tx {
                    if let Err(e) = tx.try_send(DaemonEvent::Command(Command::Quit, None)) {
                        log::warn!("menubar quit command failed: {e}");
                        (iv.stop)();
                    } else {
                        (iv.wake)();
                    }
                } else {
                    (iv.stop)();
                }
            }
        }
    }
}

define_class!(
    /// Non-activating borderless `NSPanel` for the CPU-drawn dropdown that preserves
    /// exact multi-monitor coordinates and never activates PengWM or becomes key/main.
    #[unsafe(super = NSPanel)]
    #[thread_kind = MainThreadOnly]
    #[name = "PengwmDropdownPanel"]
    struct DropdownPanel;

    // SAFETY: NSObjectProtocol imposes no runtime requirements.
    unsafe impl NSObjectProtocol for DropdownPanel {}

    impl DropdownPanel {
        // SAFETY: matches `constrainFrameRect:toScreen:` to prevent AppKit from
        // pulling secondary-display panels back onto the primary display.
        #[unsafe(method(constrainFrameRect:toScreen:))]
        unsafe fn constrain_frame_rect(
            &self,
            frame_rect: NSRect,
            _screen: Option<&NSScreen>,
        ) -> NSRect {
            frame_rect
        }

        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            false
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }
    }
);

struct OpenDropdown {
    generation: u64,
    panel: Retained<DropdownPanel>,
    global_monitor: Option<Retained<AnyObject>>,
    local_monitor: Option<Retained<AnyObject>>,
    space_observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    screen_observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    closed: bool,
}

impl OpenDropdown {
    fn teardown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if let Some(monitor) = self.global_monitor.take() {
            // SAFETY: `monitor` was returned by `NSEvent::addGlobalMonitorForEventsMatchingMask_handler`.
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        if let Some(monitor) = self.local_monitor.take() {
            // SAFETY: `monitor` was returned by `NSEvent::addLocalMonitorForEventsMatchingMask_handler`.
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        if let Some(observer) = self.space_observer.take() {
            let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: `observer` was registered on `ws_center`.
            unsafe { ws_center.removeObserver(observer.as_ref()) };
        }
        if let Some(observer) = self.screen_observer.take() {
            let default_center = NSNotificationCenter::defaultCenter();
            // SAFETY: `observer` was registered on `default_center`.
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

struct Active {
    open: Option<OpenDropdown>,
    item: Retained<NSStatusItem>,
    target: Retained<DropdownTarget>,
}

struct Controller {
    mtm: MainThreadMarker,
    state: Arc<Mutex<Option<Arc<BarState>>>>,
    update: UpdateState,
    scheduler: UpdateScheduler,
    event_tx: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
    wake: fn(),
    stop: fn(),
    active: Option<Active>,
}

thread_local! {
    static MENUBAR: RefCell<Option<Controller>> = const { RefCell::new(None) };
}

extern "C" fn sync_trampoline(_: *mut core::ffi::c_void) {
    sync_on_main();
}

fn sync_on_main() {
    autoreleasepool(|_| {
        let removed = MENUBAR.with(|cell| {
            let mut slot = cell.borrow_mut();
            let c = slot.as_mut()?;
            if DESIRED_ENABLED.load(Ordering::SeqCst) {
                c.scheduler.tick(true);
                if c.active.is_some() {
                    return None;
                }
                let target = DropdownTarget::new(
                    c.mtm,
                    Arc::clone(&c.state),
                    Arc::clone(&c.update),
                    Arc::clone(&c.event_tx),
                    c.wake,
                    c.stop,
                );
                let item =
                    NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
                if let Some(button) = item.button(c.mtm) {
                    button.setImage(Some(&build_menubar_icon()));
                    // SAFETY: `target` is cleared before `removeStatusItem` and lives in `Active`.
                    unsafe {
                        button.setTarget(Some(&target));
                        button.setAction(Some(Sel::register(c"toggleDropdown:")));
                    }
                    button.sendActionOn(NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown);
                }
                c.active = Some(Active {
                    open: None,
                    item,
                    target,
                });
                None
            } else {
                c.active.take().map(|active| (c.mtm, active))
            }
        });
        if let Some((mtm, active)) = removed {
            remove_active(mtm, active);
        }
    });
}

fn remove_active(mtm: MainThreadMarker, mut active: Active) {
    clear_hit_guard();
    DROPDOWN_OPEN.store(false, Ordering::Release);
    if let Some(mut open) = active.open.take() {
        open.teardown();
    }
    if let Some(button) = active.item.button(mtm) {
        button.highlight(false);
        // SAFETY: clears unretained `target`/`action` before removing status item so
        // any autoreleased button instance cannot dangle into a dropped `DropdownTarget`.
        unsafe {
            button.setTarget(None);
            button.setAction(None);
        }
    }
    NSStatusBar::systemStatusBar().removeStatusItem(&active.item);
    drop(active.item);
    drop(active.target);
}

fn dismiss_on_main(cause: DismissCause, expected_generation: Option<u64>) {
    autoreleasepool(|_| {
        let taken = MENUBAR.with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else {
                return None;
            };
            let c = slot.as_mut()?;
            let a = c.active.as_mut()?;
            if let Some(expected) = expected_generation {
                if a.open.as_ref().is_none_or(|o| o.generation != expected) {
                    return None;
                }
            }
            let open = a.open.take()?;
            let button = a.item.button(c.mtm);
            Some((c.mtm, open, button))
        });
        let Some((mtm, mut open, button)) = taken else {
            return;
        };
        let frame = open.panel.frame();
        match cause {
            DismissCause::DropdownClick => {
                stamp_closing_click_rect(frame, primary_screen_height(mtm));
            }
            DismissCause::Other => {
                clear_hit_guard();
            }
        }
        DROPDOWN_OPEN.store(false, Ordering::Release);
        if let Some(button) = button {
            button.highlight(false);
        }
        open.teardown();
    });
}

fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
    NSScreen::screens(mtm)
        .firstObject()
        .map(|screen| screen.frame().size.height)
        .unwrap_or(0.0)
}

fn rect_to_cg(frame: NSRect, primary_height: f64) -> layout::Rect2D {
    layout::appkit_to_cg_rect(
        layout::Rect2D::new(
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
        ),
        primary_height,
    )
}

fn appkit_rect(rect: layout::Rect2D) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
}

fn set_open_rect(frame: NSRect, primary_height: f64) {
    if let Ok(mut guard) = HIT_GUARD.lock() {
        guard.open_rect = Some(rect_to_cg(frame, primary_height));
        guard.closing_click = None;
    }
}

fn stamp_closing_click_rect(frame: NSRect, primary_height: f64) {
    if let Ok(mut guard) = HIT_GUARD.lock() {
        guard.open_rect = None;
        guard.closing_click = Some((rect_to_cg(frame, primary_height), Instant::now()));
    }
}

fn clear_hit_guard() {
    if let Ok(mut guard) = HIT_GUARD.lock() {
        guard.open_rect = None;
        guard.closing_click = None;
    }
}

fn resolve_button_screen(
    mtm: MainThreadMarker,
    button_window: &NSWindow,
    button_rect: NSRect,
) -> Option<Retained<NSScreen>> {
    let screens = NSScreen::screens(mtm);
    let center_x = button_rect.origin.x + button_rect.size.width * 0.5;
    let center_y = button_rect.origin.y + button_rect.size.height * 0.5;
    button_window
        .screen()
        .or_else(|| {
            screens.iter().find(|screen| {
                let frame = screen.frame();
                center_x >= frame.origin.x
                    && center_x < frame.origin.x + frame.size.width
                    && center_y >= frame.origin.y
                    && center_y < frame.origin.y + frame.size.height
            })
        })
        .or_else(|| NSScreen::mainScreen(mtm))
        .or_else(|| screens.firstObject())
}

fn install_dismiss_monitors(
    mtm: MainThreadMarker,
    generation: u64,
    panel: Retained<DropdownPanel>,
    button_window: &NSWindow,
    button_screen_rect: layout::Rect2D,
) -> OpenDropdown {
    let click_mask =
        NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;

    let global_block = RcBlock::new(move |event_ptr: NonNull<NSEvent>| {
        // SAFETY: AppKit passes a valid non-null `NSEvent` pointer.
        let event = unsafe { event_ptr.as_ref() };
        let loc = NSEvent::mouseLocation();
        // Let `toggleDropdown:` handle clicks directly on the status bar icon so
        // a second click cleanly closes instead of close-then-reopen.
        if button_screen_rect.contains(loc.x, loc.y) {
            return;
        }
        record_monitor_dismiss(event.timestamp());
        if MainThreadMarker::new().is_some() {
            dismiss_on_main(DismissCause::Other, None);
        } else {
            dismiss_any_async();
        }
    });
    let global_monitor =
        NSEvent::addGlobalMonitorForEventsMatchingMask_handler(click_mask, &global_block);

    let dropdown_addr = Retained::as_ptr(&panel) as usize;
    let button_addr = (button_window as *const NSWindow) as usize;
    let local_block = RcBlock::new(move |event_ptr: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a valid non-null `NSEvent` pointer on the main thread.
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

    let space_block = RcBlock::new(|_note: NonNull<NSNotification>| {
        if MainThreadMarker::new().is_some() {
            dismiss_on_main(DismissCause::Other, None);
        } else {
            dismiss_any_async();
        }
    });
    let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: standard `NSWorkspace` notification registration; removed in `OpenDropdown::teardown`.
    let space_observer = unsafe {
        ws_center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceActiveSpaceDidChangeNotification),
            None,
            None,
            &space_block,
        )
    };

    let screen_block = RcBlock::new(|_note: NonNull<NSNotification>| {
        if MainThreadMarker::new().is_some() {
            dismiss_on_main(DismissCause::Other, None);
        } else {
            dismiss_any_async();
        }
    });
    let default_center = NSNotificationCenter::defaultCenter();
    // SAFETY: standard `NSNotificationCenter` registration; removed in `OpenDropdown::teardown`.
    let screen_observer = unsafe {
        default_center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &screen_block,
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

fn open_dropdown(target: &DropdownTarget) {
    autoreleasepool(|_| {
        let mtm = target.mtm();
        let snapshot = MENUBAR.with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else {
                return None;
            };
            let c = slot.as_mut()?;
            let active = c.active.as_mut()?;
            let stale_open = active.open.take();
            let item = active.item.clone();
            let target_retained = active.target.clone();
            Some((stale_open, item, target_retained))
        });
        let Some((stale_open, item, target_retained)) = snapshot else {
            return;
        };
        if let Some(mut stale) = stale_open {
            clear_hit_guard();
            DROPDOWN_OPEN.store(false, Ordering::Release);
            stale.teardown();
        }

        let Some(button) = item.button(mtm) else {
            return;
        };
        let Some(button_window) = button.window() else {
            return;
        };
        // Convert button bounds from view space -> window base space -> screen space.
        let button_in_window = button.convertRect_toView(button.bounds(), None);
        let button_rect = button_window.convertRectToScreen(button_in_window);

        let Some(screen) = resolve_button_screen(mtm, &button_window, button_rect) else {
            return;
        };
        let screen_frame = screen.frame();
        let visible = screen.visibleFrame();
        let primary_height = primary_screen_height(mtm);

        // Snapshot shared state sequentially so no two mutexes are held simultaneously,
        // and keep the waiting path lock-light by skipping state/update locks.
        let iv = target.ivars();
        let is_waiting = iv.event_tx.lock().unwrap().is_none();
        let (bar_state, update_tag) = if is_waiting {
            (None, None)
        } else {
            let bar_state = iv.state.lock().unwrap().as_ref().map(Arc::clone);
            let update_tag = iv.update.lock().unwrap().clone();
            (bar_state, update_tag)
        };

        let dropdown_layout = layout::build_layout(
            is_waiting,
            bar_state,
            update_tag.as_deref(),
            visible.size.height,
        );
        let frame = layout::anchor_panel_frame_appkit(
            layout::Rect2D::new(
                button_rect.origin.x,
                button_rect.origin.y,
                button_rect.size.width,
                button_rect.size.height,
            ),
            layout::Rect2D::new(
                screen_frame.origin.x,
                screen_frame.origin.y,
                screen_frame.size.width,
                screen_frame.size.height,
            ),
            layout::Rect2D::new(
                visible.origin.x,
                visible.origin.y,
                visible.size.width,
                visible.size.height,
            ),
            dropdown_layout.width,
            dropdown_layout.viewport_height,
        );
        let panel_rect = appkit_rect(frame);

        let panel: Retained<DropdownPanel> = unsafe {
            let allocated = DropdownPanel::alloc(mtm);
            msg_send![
                allocated,
                initWithContentRect: panel_rect,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        };
        // SAFETY: `Retained<DropdownPanel>` owns the sole reference; prevent double-release on close.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setHidesOnDeactivate(false);
        panel.setFloatingPanel(true);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setLevel(POPUP_MENU_WINDOW_LEVEL);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary,
        );

        let view_allocated = DropdownView::alloc(mtm).set_ivars(ViewIvars {
            layout: dropdown_layout,
            styles: DrawTextStyles::new(),
            scroll: Cell::new(0.0),
            highlight: HoverHighlight::new(mtm),
            target: target_retained,
        });
        let view_rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(frame.width, frame.height),
        );
        // SAFETY: initializes `DropdownView` (`NSView` subclass) with its content bounds.
        let view: Retained<DropdownView> =
            unsafe { msg_send![super(view_allocated), initWithFrame: view_rect] };

        let owner: &AnyObject = unsafe { &*(Retained::as_ptr(&view).cast::<AnyObject>()) };
        let tracking_options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect;
        // SAFETY: `view` retains the tracking area and AppKit keeps a non-owning reference to `owner`.
        let tracking_area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                view_rect,
                tracking_options,
                Some(owner),
                None,
            )
        };
        view.addTrackingArea(&tracking_area);
        view.addSubview(&view.ivars().highlight);
        panel.setContentView(Some(&view));

        let generation = OPEN_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        let button_screen_rect = layout::Rect2D::new(
            button_rect.origin.x,
            button_rect.origin.y,
            button_rect.size.width,
            button_rect.size.height,
        );
        let open =
            install_dismiss_monitors(mtm, generation, panel, &button_window, button_screen_rect);
        let panel_to_show = open.panel.clone();
        let actual_frame = open.panel.frame();

        // Publish state and hit guard before presenting so any synchronous dismissal
        // triggered during presentation sees a fully stored `OpenDropdown`.
        let stored = MENUBAR.with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else {
                return Err(open);
            };
            let Some(c) = slot.as_mut() else {
                return Err(open);
            };
            let Some(active) = c.active.as_mut() else {
                return Err(open);
            };
            if active.open.is_some() {
                return Err(open);
            }
            active.open = Some(open);
            Ok(())
        });

        match stored {
            Ok(()) => {
                set_open_rect(actual_frame, primary_height);
                DROPDOWN_OPEN.store(true, Ordering::Release);
                panel_to_show.orderFrontRegardless();
                button.highlight(true);
                // Re-apply highlight after `LeftMouseDown` tracking finishes so
                // `NSButtonCell` does not immediately clear the pressed state.
                cf::dispatch_main_async(sync_highlight_trampoline);
            }
            Err(mut open) => {
                button.highlight(false);
                open.teardown();
            }
        }
    });
}

struct ViewIvars {
    layout: layout::DropdownLayout,
    styles: DrawTextStyles,
    scroll: Cell<f64>,
    highlight: Retained<HoverHighlight>,
    target: Retained<DropdownTarget>,
}

struct DrawTextStyles {
    action: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    workspace_active: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    checkmark: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    count: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    subitem: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    info: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
}

impl DrawTextStyles {
    fn new() -> Self {
        let regular_13 = NSFont::systemFontOfSize(13.0);
        // SAFETY: `NSFontWeightMedium` is an AppKit extern constant initialized with AppKit.
        let medium_13 = NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightMedium });
        let regular_12 = NSFont::systemFontOfSize(12.0);

        let white = NSColor::whiteColor();
        let muted_count = NSColor::colorWithWhite_alpha(1.0, 0.45);
        let muted_subitem = NSColor::colorWithWhite_alpha(1.0, 0.58);
        let muted_info = NSColor::colorWithWhite_alpha(1.0, 0.55);

        Self {
            action: build_text_attrs(&regular_13, &white, NSTextAlignment::Left),
            workspace_active: build_text_attrs(&medium_13, &white, NSTextAlignment::Left),
            checkmark: build_text_attrs(&medium_13, &white, NSTextAlignment::Right),
            count: build_text_attrs(&regular_12, &muted_count, NSTextAlignment::Right),
            subitem: build_text_attrs(&regular_12, &muted_subitem, NSTextAlignment::Left),
            info: build_text_attrs(&regular_12, &muted_info, NSTextAlignment::Left),
        }
    }
}

fn build_text_attrs(
    font: &NSFont,
    color: &NSColor,
    alignment: NSTextAlignment,
) -> Retained<NSDictionary<NSAttributedStringKey, AnyObject>> {
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    paragraph.setAlignment(alignment);

    // SAFETY: `NSAttributedStringKey` keys match `NSFont`, `NSColor`, and `NSParagraphStyle` values.
    unsafe {
        let keys = [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ];
        let objects: [&AnyObject; 3] = [
            &*((font as *const NSFont).cast::<AnyObject>()),
            &*((color as *const NSColor).cast::<AnyObject>()),
            &*((&*paragraph as *const NSMutableParagraphStyle).cast::<AnyObject>()),
        ];
        NSDictionary::from_slices(&keys, &objects)
    }
}

/// Draws a single line vertically centered in `[row_y, row_y + row_height)`.
unsafe fn draw_single_line(
    text: &str,
    x: f64,
    width: f64,
    row_y: f64,
    row_height: f64,
    attrs: &NSDictionary<NSAttributedStringKey, AnyObject>,
) {
    if width <= 0.0 || text.is_empty() {
        return;
    }
    let ns_text = NSString::from_str(text);
    let measured = ns_text.sizeWithAttributes(Some(attrs));
    let line_height = measured.height.max(1.0).min(row_height);
    let draw_y = row_y + (row_height - line_height) * 0.5;
    ns_text.drawInRect_withAttributes(
        NSRect::new(NSPoint::new(x, draw_y), NSSize::new(width, line_height)),
        Some(attrs),
    );
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    #[name = "PengwmDropdownView"]
    struct DropdownView;

    // SAFETY: NSObjectProtocol imposes no runtime requirements.
    unsafe impl NSObjectProtocol for DropdownView {}

    impl DropdownView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // SAFETY: matches `- (BOOL)acceptsFirstMouse:(nullable NSEvent *)event`.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        // SAFETY: matches `drawRect:` — AppKit calls this on the main thread when painting.
        #[unsafe(method(drawRect:))]
        unsafe fn draw_rect(&self, _dirty_rect: NSRect) {
            autoreleasepool(|_| {
                let bounds = self.bounds();
                let bg = NSColor::colorWithSRGBRed_green_blue_alpha(
                    28.0 / 255.0,
                    28.0 / 255.0,
                    30.0 / 255.0,
                    0.94,
                );
                bg.setFill();
                let capsule = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    bounds,
                    layout::CORNER_RADIUS,
                    layout::CORNER_RADIUS,
                );
                capsule.fill();

                NSGraphicsContext::saveGraphicsState_class();
                capsule.addClip();

                let iv = self.ivars();
                let scroll = iv.scroll.get();
                let styles = &iv.styles;
                let row_right = iv.layout.row_right_edge();
                let text_right = (row_right - (layout::ITEM_PADDING_X - layout::PADDING_X)).max(0.0);

                for row in &iv.layout.rows {
                    let y = row.top - scroll;
                    if y + row.height < 0.0 || y > bounds.size.height {
                        continue;
                    }

                    match row.kind {
                        layout::RowKind::Separator => {
                            let sep_x = layout::PADDING_X + SEPARATOR_EXTRA_INSET;
                            let sep_w = (row_right - SEPARATOR_EXTRA_INSET - sep_x).max(0.0);
                            let sep_y = y + (row.height - 1.0) * 0.5;
                            NSColor::colorWithWhite_alpha(1.0, 0.12).setFill();
                            NSBezierPath::fillRect(NSRect::new(
                                NSPoint::new(sep_x, sep_y),
                                NSSize::new(sep_w, 1.0),
                            ));
                        }
                        layout::RowKind::Workspace { ws_idx } => {
                            let Some(ws) = iv.layout.workspace_row(ws_idx) else {
                                continue;
                            };
                            let label_attrs = if ws.active {
                                &styles.workspace_active
                            } else {
                                &styles.action
                            };
                            let mut right_cursor = text_right;
                            if let Some(n) = ws.count {
                                let count_x = (right_cursor - COUNT_RESERVED_WIDTH)
                                    .max(layout::ITEM_PADDING_X);
                                let count_w = (right_cursor - count_x).max(0.0);
                                let mut count_buf = [0u8; 20];
                                let count_str = layout::format_count(n, &mut count_buf);
                                draw_single_line(
                                    count_str,
                                    count_x,
                                    count_w,
                                    y,
                                    row.height,
                                    &styles.count,
                                );
                                right_cursor =
                                    (count_x - INLINE_SLOT_GAP).max(layout::ITEM_PADDING_X);
                            }
                            if ws.active {
                                let check_x = (right_cursor - CHECKMARK_RESERVED_WIDTH)
                                    .max(layout::ITEM_PADDING_X);
                                let check_w = (right_cursor - check_x).max(0.0);
                                draw_single_line(
                                    "\u{2713}",
                                    check_x,
                                    check_w,
                                    y,
                                    row.height,
                                    &styles.checkmark,
                                );
                                right_cursor =
                                    (check_x - INLINE_SLOT_GAP).max(layout::ITEM_PADDING_X);
                            }
                            let label_w = (right_cursor - layout::ITEM_PADDING_X).max(0.0);
                            draw_single_line(
                                ws.label,
                                layout::ITEM_PADDING_X,
                                label_w,
                                y,
                                row.height,
                                label_attrs,
                            );
                        }
                        layout::RowKind::Action(_) => {
                            let label = iv.layout.row_label(row.kind).unwrap_or("");
                            let label_w = (text_right - layout::ITEM_PADDING_X).max(0.0);
                            draw_single_line(
                                label,
                                layout::ITEM_PADDING_X,
                                label_w,
                                y,
                                row.height,
                                &styles.action,
                            );
                        }
                        layout::RowKind::SubItem { .. } | layout::RowKind::EmptySubItem => {
                            let label = iv.layout.row_label(row.kind).unwrap_or("");
                            let x = layout::ITEM_PADDING_X + SUBITEM_INDENT;
                            let label_w = (text_right - x).max(0.0);
                            draw_single_line(label, x, label_w, y, row.height, &styles.subitem);
                        }
                        layout::RowKind::Info(_) => {
                            let label = iv.layout.row_label(row.kind).unwrap_or("");
                            let label_w = (text_right - layout::ITEM_PADDING_X).max(0.0);
                            draw_single_line(
                                label,
                                layout::ITEM_PADDING_X,
                                label_w,
                                y,
                                row.height,
                                &styles.info,
                            );
                        }
                    }
                }

                if let Some(thumb) = iv.layout.scroll_thumb_rect(scroll) {
                    NSColor::colorWithWhite_alpha(1.0, 0.28).setFill();
                    let radius = layout::SCROLL_TRACK_WIDTH / 2.0;
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        appkit_rect(thumb),
                        radius,
                        radius,
                    )
                    .fill();
                }

                NSGraphicsContext::restoreGraphicsState_class();

                if bounds.size.width > 1.0 && bounds.size.height > 1.0 {
                    let stroke_rect = NSRect::new(
                        NSPoint::new(bounds.origin.x + 0.5, bounds.origin.y + 0.5),
                        NSSize::new(bounds.size.width - 1.0, bounds.size.height - 1.0),
                    );
                    let border_radius = (layout::CORNER_RADIUS - 0.5).max(0.0);
                    NSColor::colorWithWhite_alpha(1.0, 0.14).setStroke();
                    let outline = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        stroke_rect,
                        border_radius,
                        border_radius,
                    );
                    outline.setLineWidth(1.0);
                    outline.stroke();
                }
            });
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            self.update_hover_from_event(event);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.update_hover_from_event(event);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().highlight.update(None);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let iv = self.ivars();
            let Some(idx) = iv.layout.hit_test(point.x, point.y, iv.scroll.get()) else {
                return;
            };
            let Some(action) = iv.layout.rows[idx].kind.action() else {
                return;
            };
            // Keep `self` alive across synchronous panel close and `target` alive for the action.
            let _keep_view = self.retain();
            let target = iv.target.clone();
            dismiss_on_main(DismissCause::DropdownClick, None);
            target.execute_action(action);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let iv = self.ivars();
            if !iv.layout.is_scrollable() {
                return;
            }
            let raw_delta = event.scrollingDeltaY();
            let delta = if event.hasPreciseScrollingDeltas() {
                raw_delta
            } else {
                raw_delta * 10.0
            };
            let old_scroll = iv.scroll.get();
            let new_scroll = iv.layout.clamp_scroll(old_scroll - delta);
            if new_scroll != old_scroll {
                iv.scroll.set(new_scroll);
                self.setNeedsDisplay(true);
            }
            self.update_hover_from_event(event);
        }
    }
);

impl DropdownView {
    fn update_hover_from_event(&self, event: &NSEvent) {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let iv = self.ivars();
        let scroll = iv.scroll.get();
        let highlight = iv
            .layout
            .hit_test(point.x, point.y, scroll)
            .and_then(|index| iv.layout.hover_highlight_rect(index, scroll));
        iv.highlight.update(highlight.map(appkit_rect));
    }
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[name = "PengwmDropdownHoverHighlight"]
    struct HoverHighlight;

    unsafe impl NSObjectProtocol for HoverHighlight {}

    impl HoverHighlight {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            NSColor::colorWithWhite_alpha(1.0, 0.12).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                self.bounds(),
                HOVER_CORNER_RADIUS,
                HOVER_CORNER_RADIUS,
            )
            .fill();
        }
    }
);

impl HoverHighlight {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let allocated = Self::alloc(mtm).set_ivars(());
        let view: Retained<Self> =
            unsafe { msg_send![super(allocated), initWithFrame: NSRect::ZERO] };
        // Move a row-sized backing on hover. Repainting the dropdown's buffered
        // panel on every transition accumulates graphics surfaces on macOS 27.
        view.setWantsLayer(true);
        view.setHidden(true);
        view
    }

    fn update(&self, frame: Option<NSRect>) {
        if let Some(frame) = frame {
            if frame != self.frame() {
                self.setFrame(frame);
            }
            if self.isHidden() {
                self.setHidden(false);
            }
        } else if !self.isHidden() {
            self.setHidden(true);
        }
    }
}

/// Draw a 14x14 template 2x2 grid icon via `NSBezierPath` so we do not pull in
/// CoreSVG / SF Symbols just for the status bar glyph.
fn build_menubar_icon() -> Retained<NSImage> {
    let image = NSImage::imageWithSize_flipped_drawingHandler(
        NSSize::new(14.0, 14.0),
        false,
        &RcBlock::new(|_| {
            NSColor::blackColor().setFill();
            for (x, y) in [(1.0, 8.0), (8.0, 8.0), (1.0, 1.0), (8.0, 1.0)] {
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    NSRect::new(NSPoint::new(x, y), NSSize::new(5.0, 5.0)),
                    1.0,
                    1.0,
                )
                .fill();
            }
            objc2::runtime::Bool::YES
        }),
    );
    image.setTemplate(true);
    image.setAccessibilityDescription(Some(&NSString::from_str("PengWM workspaces")));
    image
}

/// Initialize the menubar controller on the main thread and apply initial visibility.
pub fn init(
    mtm: MainThreadMarker,
    state: Arc<Mutex<Option<Arc<BarState>>>>,
    update: UpdateState,
    event_tx: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
    enabled: bool,
    wake: fn(),
    stop: fn(),
) {
    let previous = MENUBAR.with(|cell| {
        cell.borrow_mut().replace(Controller {
            mtm,
            state,
            update: Arc::clone(&update),
            scheduler: UpdateScheduler::new(update),
            event_tx,
            wake,
            stop,
            active: None,
        })
    });
    if let Some(mut old) = previous {
        if let Some(active) = old.active.take() {
            autoreleasepool(|_| remove_active(old.mtm, active));
        }
    }
    set_enabled(enabled);
}

/// Poll scheduled update checks while the menubar is enabled.
pub fn tick_update_check() {
    if DESIRED_ENABLED.load(Ordering::SeqCst) {
        MENUBAR.with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if let Some(c) = slot.as_mut() {
                    c.scheduler.tick(true);
                }
            }
        });
    }
}

/// Live-toggle the status bar item (and dismiss any open dropdown when disabled).
pub fn set_enabled(enabled: bool) {
    DESIRED_ENABLED.store(enabled, Ordering::SeqCst);
    if MainThreadMarker::new().is_some() {
        sync_on_main();
    } else {
        cf::dispatch_main_async(sync_trampoline);
    }
}
