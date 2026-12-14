mod dismiss;
mod layer;
mod surface;
mod view;

use std::cell::RefCell;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, NSObjectProtocol, Sel};
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSBezierPath, NSColor, NSEventMask, NSImage, NSPanel,
    NSScreen, NSStatusBar, NSStatusItem, NSTrackingArea, NSTrackingAreaOptions,
    NSVariableStatusItemLength, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString};
use pengwm_core::command::{BarState, Command};

use self::dismiss::{
    clear_hit_guard, clear_monitor_dismiss, install_dismiss_monitors, next_generation,
    set_open_rect, stamp_closing_click_rect, take_should_suppress_reopen, DismissCause,
    OpenDropdown, DROPDOWN_OPEN,
};
use self::view::DropdownView;
use crate::event_loop::DaemonEvent;
use crate::macos::{cf, menubar_layout as layout, overlay};
use crate::update_check::{self, UpdateScheduler, UpdateState};

pub use self::dismiss::{
    contains_recent_dropdown_point, dismiss_from_event_tap, is_open, open_generation,
};

const POPUP_MENU_WINDOW_LEVEL: isize = 101;

static DESIRED_ENABLED: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
struct MenubarDeps {
    state: Arc<Mutex<Option<Arc<BarState>>>>,
    update: UpdateState,
    event_tx: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
    wake: fn(),
    stop: fn(),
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

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenubarDeps]
    #[name = "PengwmDropdownTarget"]
    struct DropdownTarget;

    unsafe impl NSObjectProtocol for DropdownTarget {}

    impl DropdownTarget {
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
            if take_should_suppress_reopen(current_ts) {
                return;
            }
            open_dropdown(self);
        }
    }
);

impl DropdownTarget {
    fn new(mtm: MainThreadMarker, deps: MenubarDeps) -> Retained<Self> {
        let allocated = Self::alloc(mtm).set_ivars(deps);
        unsafe { msg_send![super(allocated), init] }
    }

    fn send_command(&self, command: Command) -> bool {
        let deps = self.ivars();
        let tx = deps.event_tx.lock().unwrap().clone();
        let Some(tx) = tx else {
            return false;
        };
        if let Err(e) = tx.try_send(DaemonEvent::Command(command, None)) {
            log::warn!("menubar command send failed: {e}");
            false
        } else {
            (deps.wake)();
            true
        }
    }

    fn execute_action(&self, action: layout::DropdownAction) {
        let deps = self.ivars();
        match action {
            layout::DropdownAction::OpenAccessibility => {
                log::info!("menubar opening System Settings → Accessibility");
                let mut command = crate::startup::child_command("/usr/bin/open");
                command.arg(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
                );
                match command.spawn() {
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
                let mut command = crate::startup::child_command(bin);
                command
                    .args(["update", "--yes"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                match command.spawn() {
                    Ok(child) => crate::child_reaper::track(child),
                    Err(e) => log::warn!("launching pengwm update failed: {e}"),
                }
            }
            layout::DropdownAction::SkipUpdate => {
                let Some(tag) = deps.update.lock().unwrap().clone() else {
                    return;
                };
                match update_check::write_skipped_tag(&tag) {
                    Ok(()) => {
                        *deps.update.lock().unwrap() = None;
                        log::info!("menubar skipping update {tag} (recorded in skip-update)");
                    }
                    Err(e) => log::warn!("could not record skip for {tag}: {e}"),
                }
            }
            layout::DropdownAction::SwitchWorkspace(id) => {
                log::debug!("menubar switching to workspace {id}");
                self.send_command(Command::Workspace { id });
            }
            layout::DropdownAction::Quit => {
                log::info!("menubar quit — shutting down PengWM");
                if !self.send_command(Command::Quit) {
                    (deps.stop)();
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

    unsafe impl NSObjectProtocol for DropdownPanel {}

    impl DropdownPanel {
        // Prevent AppKit from pulling secondary-display panels back onto the primary display.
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

struct Active {
    open: Option<OpenDropdown>,
    item: Retained<NSStatusItem>,
    target: Retained<DropdownTarget>,
}

struct Controller {
    mtm: MainThreadMarker,
    deps: MenubarDeps,
    scheduler: UpdateScheduler,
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
                let target = DropdownTarget::new(c.mtm, c.deps.clone());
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

fn rect2d_from_ns(rect: NSRect) -> layout::Rect2D {
    layout::Rect2D::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    )
}

fn appkit_rect(rect: layout::Rect2D) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
}

fn resolve_button_screen(
    mtm: MainThreadMarker,
    button_window: &NSWindow,
    button_rect: layout::Rect2D,
) -> Option<Retained<NSScreen>> {
    let screens = NSScreen::screens(mtm);
    let center_x = button_rect.x + button_rect.width * 0.5;
    let center_y = button_rect.y + button_rect.height * 0.5;
    button_window
        .screen()
        .or_else(|| {
            screens
                .iter()
                .find(|screen| rect2d_from_ns(screen.frame()).contains(center_x, center_y))
        })
        .or_else(|| NSScreen::mainScreen(mtm))
        .or_else(|| screens.firstObject())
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
        let button_in_window = button.convertRect_toView(button.bounds(), None);
        let button_screen_rect =
            rect2d_from_ns(button_window.convertRectToScreen(button_in_window));

        let Some(screen) = resolve_button_screen(mtm, &button_window, button_screen_rect) else {
            return;
        };
        let screen_frame = rect2d_from_ns(screen.frame());
        let visible = rect2d_from_ns(screen.visibleFrame());
        let primary_height = primary_screen_height(mtm);

        // Snapshot shared state sequentially so no two mutexes are held simultaneously,
        // and keep the waiting path lock-light by skipping state/update locks.
        let deps = target.ivars();
        let is_waiting = deps.event_tx.lock().unwrap().is_none();
        let (bar_state, update_tag) = if is_waiting {
            (None, None)
        } else {
            let bar_state = deps.state.lock().unwrap().as_ref().map(Arc::clone);
            let update_tag = deps.update.lock().unwrap().clone();
            (bar_state, update_tag)
        };

        let dropdown_layout =
            layout::build_layout(is_waiting, bar_state, update_tag.as_deref(), visible.height);
        let frame = layout::anchor_panel_frame_appkit(
            button_screen_rect,
            screen_frame,
            visible,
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
        overlay::configure_overlay_window(&panel, POPUP_MENU_WINDOW_LEVEL);
        panel.setHidesOnDeactivate(false);
        panel.setFloatingPanel(true);

        let view_rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(frame.width, frame.height),
        );
        let view = DropdownView::new(mtm, view_rect, dropdown_layout, target_retained);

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
        panel.setContentView(Some(&view));
        view.install_scroll_artwork(panel.backingScaleFactor());

        let generation = next_generation();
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
    let deps = MenubarDeps {
        state,
        update: Arc::clone(&update),
        event_tx,
        wake,
        stop,
    };
    let previous = MENUBAR.with(|cell| {
        cell.borrow_mut().replace(Controller {
            mtm,
            deps,
            scheduler: UpdateScheduler::new(update),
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

#[cfg(test)]
#[path = "tests/menubar.rs"]
mod tests;
