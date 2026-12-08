use std::cell::RefCell;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use pengwm_core::command::{BarState, Command};

use crate::event_loop::DaemonEvent;
use crate::macos::cf;
use crate::update_check::{self, UpdateScheduler, UpdateState};

static DESIRED_ENABLED: AtomicBool = AtomicBool::new(false);

pub struct MenuTargetIvars {
    state: Arc<Mutex<Option<BarState>>>,
    update: UpdateState,
    event_tx: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
    wake_fn: fn(),
    stop_fn: fn(),
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuTargetIvars]
    #[name = "PengwmMenuTarget"]
    struct MenuTarget;

    // SAFETY: NSObjectProtocol imposes no runtime requirements.
    unsafe impl NSObjectProtocol for MenuTarget {}

    // SAFETY: NSMenuDelegate is a pure optional-method protocol; we implement
    // only menuWillOpen:, whose signature matches below.
    unsafe impl NSMenuDelegate for MenuTarget {
        // SAFETY: matches the generated `menuWillOpen:` selector.
        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, menu: &NSMenu) {
            let ivars = self.ivars();
            rebuild_menu(menu, &ivars.state, &ivars.update, &ivars.event_tx, self);
        }
    }

    impl MenuTarget {
        // SAFETY: matches `openAccessibility:` — deep-links System Settings to
        // Privacy & Security → Accessibility while waiting for permission.
        #[unsafe(method(openAccessibility:))]
        fn open_accessibility(&self, _sender: &NSMenuItem) {
            log::info!("menubar opening System Settings → Accessibility");
            match std::process::Command::new("/usr/bin/open")
                .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
                .spawn()
            {
                Ok(child) => crate::child_reaper::track(child),
                Err(e) => log::warn!("opening Accessibility settings failed: {e}"),
            }
        }

        // SAFETY: matches `runUpdateNow:` — spawns `pengwm update --yes`
        // detached so the main loop never blocks waiting on the installer.
        #[unsafe(method(runUpdateNow:))]
        fn run_update_now(&self, _sender: &NSMenuItem) {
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

        // SAFETY: matches `skipUpdate:` — records the declined tag in
        // `$PENGWM_HOME/skip-update` and clears the shared update cell.
        #[unsafe(method(skipUpdate:))]
        fn skip_update(&self, _sender: &NSMenuItem) {
            let Some(tag) = self.ivars().update.lock().unwrap().clone() else {
                return;
            };
            match update_check::write_skipped_tag(&tag) {
                Ok(()) => {
                    *self.ivars().update.lock().unwrap() = None;
                    log::info!("menubar skipping update {tag} (recorded in skip-update)");
                }
                Err(e) => log::warn!("could not record skip for {tag}: {e}"),
            }
        }

        // SAFETY: matches `switchWorkspace:` — sends `Command::Workspace`
        // directly into the daemon's mpsc channel (zero UDS hop).
        #[unsafe(method(switchWorkspace:))]
        fn switch_workspace(&self, sender: &NSMenuItem) {
            let id = sender.tag() as u32;
            log::debug!("menubar switching to workspace {id}");
            let tx = self.ivars().event_tx.lock().unwrap().clone();
            if let Some(tx) = tx {
                if let Err(e) = tx.try_send(DaemonEvent::Command(Command::Workspace { id }, None)) {
                    log::warn!("menubar workspace switch failed: {e}");
                } else {
                    (self.ivars().wake_fn)();
                }
            }
        }

        // SAFETY: matches `quitPengwm:` — sends `Command::Quit` directly into
        // the active daemon loop, or stops NSApplication immediately if still
        // waiting for Accessibility trust.
        #[unsafe(method(quitPengwm:))]
        fn quit_pengwm(&self, _sender: &NSMenuItem) {
            log::info!("menubar quit — shutting down PengWM");
            let tx = self.ivars().event_tx.lock().unwrap().clone();
            if let Some(tx) = tx {
                if let Err(e) = tx.try_send(DaemonEvent::Command(Command::Quit, None)) {
                    log::warn!("menubar quit command failed: {e}");
                    (self.ivars().stop_fn)();
                } else {
                    (self.ivars().wake_fn)();
                }
            } else {
                (self.ivars().stop_fn)();
            }
        }
    }
);

impl MenuTarget {
    fn new(
        mtm: MainThreadMarker,
        state: Arc<Mutex<Option<BarState>>>,
        update: UpdateState,
        event_tx: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
        wake_fn: fn(),
        stop_fn: fn(),
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MenuTargetIvars {
            state,
            update,
            event_tx,
            wake_fn,
            stop_fn,
        });
        unsafe { msg_send![super(this), init] }
    }
}

/// Draw a 14x14 template 2x2 grid icon via `NSBezierPath` so we do not pull in
/// CoreSVG / SF Symbols just for the status bar glyph.
fn build_menubar_icon() -> Retained<NSImage> {
    let size = NSSize::new(14.0, 14.0);
    let handler = RcBlock::new(|_rect: NSRect| -> objc2::runtime::Bool {
        NSColor::blackColor().setFill();
        let rects = [
            NSRect::new(NSPoint::new(1.0, 8.0), NSSize::new(5.0, 5.0)),
            NSRect::new(NSPoint::new(8.0, 8.0), NSSize::new(5.0, 5.0)),
            NSRect::new(NSPoint::new(1.0, 1.0), NSSize::new(5.0, 5.0)),
            NSRect::new(NSPoint::new(8.0, 1.0), NSSize::new(5.0, 5.0)),
        ];
        for rect in rects {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, 1.0, 1.0).fill();
        }
        objc2::runtime::Bool::YES
    });
    let image = NSImage::imageWithSize_flipped_drawingHandler(size, false, &handler);
    image.setTemplate(true);
    image.setAccessibilityDescription(Some(&NSString::from_str("PengWM workspaces")));
    image
}

struct ActiveMenubar {
    _target: Retained<MenuTarget>,
    menu: Retained<NSMenu>,
    status_item: Retained<NSStatusItem>,
}

struct MenubarController {
    mtm: MainThreadMarker,
    state: Arc<Mutex<Option<BarState>>>,
    update: UpdateState,
    scheduler: UpdateScheduler,
    event_tx: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
    wake_fn: fn(),
    stop_fn: fn(),
    active: Option<ActiveMenubar>,
}

thread_local! {
    static MENUBAR: RefCell<Option<MenubarController>> = const { RefCell::new(None) };
}

extern "C" fn sync_enabled_trampoline(_context: *mut core::ffi::c_void) {
    sync_enabled_on_main();
}

fn sync_enabled_on_main() {
    objc2::rc::autoreleasepool(|_| {
        let desired = DESIRED_ENABLED.load(Ordering::SeqCst);
        MENUBAR.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let Some(ctrl) = borrow.as_mut() else {
                return;
            };
            if desired {
                ctrl.scheduler.tick(true);
                if ctrl.active.is_some() {
                    return;
                }
                let target = MenuTarget::new(
                    ctrl.mtm,
                    Arc::clone(&ctrl.state),
                    Arc::clone(&ctrl.update),
                    Arc::clone(&ctrl.event_tx),
                    ctrl.wake_fn,
                    ctrl.stop_fn,
                );
                let menu = NSMenu::new(ctrl.mtm);
                menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
                menu.setAutoenablesItems(false);
                rebuild_menu(&menu, &ctrl.state, &ctrl.update, &ctrl.event_tx, &target);

                let item =
                    NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
                item.setMenu(Some(&menu));
                if let Some(button) = item.button(ctrl.mtm) {
                    let image = build_menubar_icon();
                    button.setImage(Some(&image));
                    button.setToolTip(Some(&NSString::from_str("PengWM workspaces")));
                }
                ctrl.active = Some(ActiveMenubar {
                    _target: target,
                    menu,
                    status_item: item,
                });
            } else if let Some(active) = ctrl.active.take() {
                active.menu.setDelegate(None);
                active.status_item.setMenu(None);
                NSStatusBar::systemStatusBar().removeStatusItem(&active.status_item);
            }
        });
    });
}

/// Initialize the in-process menubar controller on the main thread.
/// Defers `NSMenu` / `MenuTarget` / `NSStatusItem` allocation until `enabled` is `true`
/// so pill-only UI mode pays zero menu overhead.
pub fn init(
    mtm: MainThreadMarker,
    state: Arc<Mutex<Option<BarState>>>,
    update: UpdateState,
    event_tx: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
    enabled: bool,
    wake_fn: fn(),
    stop_fn: fn(),
) {
    MENUBAR.with(|cell| {
        let scheduler = UpdateScheduler::new(Arc::clone(&update));
        *cell.borrow_mut() = Some(MenubarController {
            mtm,
            state,
            update,
            scheduler,
            event_tx,
            wake_fn,
            stop_fn,
            active: None,
        });
    });

    set_enabled(enabled);
}

/// Drive the 6-hour release check cadence from thread 0 while the menubar is enabled.
pub fn tick_update_check() {
    if !DESIRED_ENABLED.load(Ordering::SeqCst) {
        return;
    }
    MENUBAR.with(|cell| {
        if let Ok(mut borrow) = cell.try_borrow_mut() {
            if let Some(ctrl) = borrow.as_mut() {
                ctrl.scheduler.tick(true);
            }
        }
    });
}

/// Live-toggle the status bar item (stopping/starting scheduled update checks).
pub fn set_enabled(enabled: bool) {
    DESIRED_ENABLED.store(enabled, Ordering::SeqCst);
    if MainThreadMarker::new().is_some() {
        sync_enabled_on_main();
    } else {
        cf::dispatch_main_async(sync_enabled_trampoline);
    }
}

fn rebuild_menu(
    menu: &NSMenu,
    state: &Mutex<Option<BarState>>,
    update: &UpdateState,
    event_tx: &Mutex<Option<mpsc::SyncSender<DaemonEvent>>>,
    target: &MenuTarget,
) {
    let mtm = target.mtm();
    menu.removeAllItems();

    let is_waiting = event_tx.lock().unwrap().is_none();
    if is_waiting {
        add_waiting_for_accessibility_items(menu, mtm, target);
        add_quit_item(menu, mtm, target);
        return;
    }

    add_update_items(menu, mtm, target, update);

    let Some(state) = state.lock().unwrap().clone() else {
        add_placeholder(menu, mtm, "Starting PengWM\u{2026}");
        add_quit_item(menu, mtm, target);
        return;
    };
    if state.workspaces.is_empty() {
        add_placeholder(menu, mtm, "No workspaces");
        add_quit_item(menu, mtm, target);
        return;
    }

    let switch = Sel::register(c"switchWorkspace:");

    for (i, ws) in state.workspaces.iter().enumerate() {
        let id = i as u32 + 1;

        let title = if ws.active {
            format!("{} \u{2713}", ws.name)
        } else {
            ws.name.clone()
        };
        let row = NSMenuItem::new(mtm);
        row.setTitle(&NSString::from_str(&title));
        row.setTag(id as isize);
        row.setToolTip(Some(&NSString::from_str(&format!(
            "{} window{}",
            ws.window_count,
            if ws.window_count == 1 { "" } else { "s" }
        ))));
        unsafe {
            row.setTarget(Some(target));
            row.setAction(Some(switch));
        }
        menu.addItem(&row);

        if ws.windows.is_empty() {
            let empty = NSMenuItem::new(mtm);
            empty.setTitle(&NSString::from_str("(empty)"));
            empty.setEnabled(false);
            empty.setIndentationLevel(1);
            menu.addItem(&empty);
        } else {
            for app in &ws.windows {
                let row = NSMenuItem::new(mtm);
                row.setTitle(&NSString::from_str(app));
                row.setEnabled(false);
                row.setIndentationLevel(1);
                menu.addItem(&row);
            }
        }
    }

    add_quit_item(menu, mtm, target);
}

fn add_quit_item(menu: &NSMenu, mtm: MainThreadMarker, target: &MenuTarget) {
    menu.addItem(&NSMenuItem::separatorItem(mtm));

    let quit = NSMenuItem::new(mtm);
    quit.setTitle(&NSString::from_str("Quit PengWM"));
    let quit_sel = Sel::register(c"quitPengwm:");
    unsafe {
        quit.setTarget(Some(target));
        quit.setAction(Some(quit_sel));
    }
    menu.addItem(&quit);
}

fn add_placeholder(menu: &NSMenu, mtm: MainThreadMarker, text: &str) {
    let item = NSMenuItem::new(mtm);
    item.setTitle(&NSString::from_str(text));
    item.setEnabled(false);
    menu.addItem(&item);
}

fn add_waiting_for_accessibility_items(menu: &NSMenu, mtm: MainThreadMarker, target: &MenuTarget) {
    let needs = NSMenuItem::new(mtm);
    needs.setTitle(&NSString::from_str("PengWM needs Accessibility \u{26A0}"));
    let sel = Sel::register(c"openAccessibility:");
    unsafe {
        needs.setTarget(Some(target));
        needs.setAction(Some(sel));
    }
    menu.addItem(&needs);

    let waiting = NSMenuItem::new(mtm);
    waiting.setTitle(&NSString::from_str("Waiting for Accessibility\u{2026}"));
    waiting.setEnabled(false);
    menu.addItem(&waiting);
}

fn add_update_items(
    menu: &NSMenu,
    mtm: MainThreadMarker,
    target: &MenuTarget,
    update: &UpdateState,
) {
    let Some(tag) = update.lock().unwrap().clone() else {
        return;
    };
    let info = NSMenuItem::new(mtm);
    info.setTitle(&NSString::from_str(&format!(
        "Update available: {tag} \u{2192} run `pengwm update`"
    )));
    info.setEnabled(false);
    menu.addItem(&info);

    let now = NSMenuItem::new(mtm);
    now.setTitle(&NSString::from_str("Update now\u{2026}"));
    let sel = Sel::register(c"runUpdateNow:");
    unsafe {
        now.setTarget(Some(target));
        now.setAction(Some(sel));
    }
    menu.addItem(&now);

    let skip = NSMenuItem::new(mtm);
    skip.setTitle(&NSString::from_str("Skip this version"));
    let skip_sel = Sel::register(c"skipUpdate:");
    unsafe {
        skip.setTarget(Some(target));
        skip.setAction(Some(skip_sel));
    }
    menu.addItem(&skip);

    menu.addItem(&NSMenuItem::separatorItem(mtm));
}
