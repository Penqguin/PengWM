use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::{mpsc, Arc};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSNumber, NSString};

use crate::adapter::AppIdentity;
use crate::event_loop::DaemonEvent;

#[allow(non_upper_case_globals)]
static NSApplicationProcessIdentifier: &str = "NSApplicationProcessIdentifier";

type ObserverToken = Retained<ProtocolObject<dyn NSObjectProtocol>>;

/// Keeps `NSWorkspace` and `NSNotificationCenter` observer tokens alive and
/// unregisters every token from its notification center on drop.
#[must_use = "dropping the guard unregisters workspace observers"]
pub struct WorkspaceObserverGuard {
    observers: Vec<(Retained<NSNotificationCenter>, ObserverToken)>,
}

impl Drop for WorkspaceObserverGuard {
    fn drop(&mut self) {
        objc2::rc::autoreleasepool(|_| unsafe {
            for (center, token) in self.observers.drain(..) {
                center.removeObserver(token.as_ref());
            }
        });
    }
}

pub fn observe(event_tx: mpsc::SyncSender<DaemonEvent>) -> WorkspaceObserverGuard {
    objc2::rc::autoreleasepool(|_| {
        // NSWorkspace notifications are posted to the workspace's own
        // notification center, NOT the default notification center.
        let ws = NSWorkspace::sharedWorkspace();
        let center = ws.notificationCenter();
        let default_center = NSNotificationCenter::defaultCenter();
        let tx = Arc::new(event_tx);

        let observers = unsafe {
            vec![
                (
                    center.clone(),
                    add_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceDidLaunchApplicationNotification,
                        0,
                    ),
                ),
                (
                    center.clone(),
                    add_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceDidActivateApplicationNotification,
                        1,
                    ),
                ),
                (
                    center.clone(),
                    add_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceDidTerminateApplicationNotification,
                        2,
                    ),
                ),
                (
                    center.clone(),
                    add_wake_observer(&center, Arc::clone(&tx), NSWorkspaceDidWakeNotification),
                ),
                (
                    center.clone(),
                    add_wake_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceScreensDidWakeNotification,
                    ),
                ),
                (
                    center.clone(),
                    add_space_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceActiveSpaceDidChangeNotification,
                    ),
                ),
                // AppKit screen parameter changes (menu-bar auto-hide, Dock resize)
                // are posted on the default notification center.
                (
                    default_center.clone(),
                    add_display_reconfigured_observer(
                        &default_center,
                        tx,
                        NSApplicationDidChangeScreenParametersNotification,
                    ),
                ),
            ]
        };

        WorkspaceObserverGuard { observers }
    })
}

use objc2_app_kit::{
    NSApplicationDidChangeScreenParametersNotification, NSRunningApplication, NSWorkspace,
    NSWorkspaceActiveSpaceDidChangeNotification, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidLaunchApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification, NSWorkspaceDidWakeNotification,
    NSWorkspaceScreensDidWakeNotification,
};

pub fn running_app_pids() -> Vec<i32> {
    objc2::rc::autoreleasepool(|_pool| {
        let ws = NSWorkspace::sharedWorkspace();
        ws.runningApplications()
            .into_iter()
            .filter(|app| {
                app.activationPolicy() == objc2_app_kit::NSApplicationActivationPolicy::Regular
            })
            .map(|app| app.processIdentifier())
            .collect()
    })
}

fn identity_from_running_app(app: &NSRunningApplication) -> AppIdentity {
    let bundle = app
        .bundleIdentifier()
        .map(|s| Arc::<str>::from(s.to_string()));
    let name = app
        .localizedName()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .map(Arc::<str>::from);
    AppIdentity { bundle, name }
}

/// Targeted identity lookup for small miss sets (`runningApplicationWithProcessIdentifier`)
/// so a single window event never scans every running application.
pub fn app_identities_for_pids(pids: &[i32]) -> Vec<(i32, AppIdentity)> {
    objc2::rc::autoreleasepool(|_pool| {
        pids.iter()
            .map(|&pid| {
                let identity = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                    .map(|app| identity_from_running_app(&app))
                    .unwrap_or_default();
                (pid, identity)
            })
            .collect()
    })
}

/// One scan of `runningApplications`, answering every pid's identity at
/// once. Used when resolving larger miss batches and GC'ing the memo.
pub fn running_app_identities() -> HashMap<i32, AppIdentity> {
    objc2::rc::autoreleasepool(|_pool| {
        let ws = NSWorkspace::sharedWorkspace();
        ws.runningApplications()
            .into_iter()
            .map(|app| (app.processIdentifier(), identity_from_running_app(&app)))
            .collect()
    })
}

fn add_observer(
    center: &NSNotificationCenter,
    tx: Arc<mpsc::SyncSender<DaemonEvent>>,
    name: &NSString,
    event_type: u8,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
        // One pool per notification: the block runs on the daemon's main
        // CFRunLoop thread, which has no NSApplication event loop to drain
        // autorelease pools — without this, AppKit/Foundation temporaries
        // from every notification accumulate as reachable memory forever.
        objc2::rc::autoreleasepool(|_pool| {
            let notif = unsafe { notification.as_ref() };
            if let Some(pid) = extract_pid(notif) {
                let event = match event_type {
                    0 => DaemonEvent::AppLaunched(pid),
                    1 => DaemonEvent::AppActivated(pid),
                    _ => DaemonEvent::AppTerminated(pid),
                };
                log::debug!("NSWorkspace notification: {:?}", event);
                if tx.try_send(event).is_ok() {
                    crate::ui::wake_main_loop();
                }
            } else {
                log::warn!(
                    "NSWorkspace notification (type={}) missing app PID in userInfo",
                    event_type
                );
            }
        });
    });

    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) }
}

/// Wake notifications carry no pid — they just mean "resync everything".
fn add_wake_observer(
    center: &NSNotificationCenter,
    tx: Arc<mpsc::SyncSender<DaemonEvent>>,
    name: &NSString,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |_notification: NonNull<NSNotification>| {
        log::info!("NSWorkspace wake notification — resyncing");
        if tx.try_send(DaemonEvent::SystemWoke).is_ok() {
            crate::ui::wake_main_loop();
        }
    });

    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) }
}

/// A native-Space switch carries no pid — it forces the Space gate's
/// detector refresh (ADR-0007) without waiting for the tick poll.
fn add_space_observer(
    center: &NSNotificationCenter,
    tx: Arc<mpsc::SyncSender<DaemonEvent>>,
    name: &NSString,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |_notification: NonNull<NSNotification>| {
        if tx.try_send(DaemonEvent::SpaceChanged).is_ok() {
            crate::ui::wake_main_loop();
        }
    });

    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) }
}

/// Screen parameter changes (menu-bar auto-hide toggles, Dock changes) force
/// an `NSScreen` top-inset refresh in UI mode without conflicting with `hud`.
fn add_display_reconfigured_observer(
    center: &NSNotificationCenter,
    tx: Arc<mpsc::SyncSender<DaemonEvent>>,
    name: &NSString,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |_notification: NonNull<NSNotification>| {
        objc2::rc::autoreleasepool(|_pool| {
            if tx.try_send(DaemonEvent::DisplayReconfigured).is_ok() {
                crate::ui::wake_main_loop();
            }
        });
    });

    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) }
}

fn extract_pid(notification: &NSNotification) -> Option<i32> {
    let user_info = notification.userInfo()?;
    // macOS 10.6+ populates `NSWorkspaceApplicationKey` with an
    // `NSRunningApplication` on all application notifications (including
    // `NSWorkspaceDidActivateApplicationNotification`, which never sets the
    // deprecated pre-10.6 `NSApplicationProcessIdentifier` key).
    unsafe {
        let app_obj: Option<Retained<NSObject>> =
            msg_send![&user_info, objectForKey: NSWorkspaceApplicationKey];
        if let Some(app) = app_obj.and_then(|obj| obj.downcast::<NSRunningApplication>().ok()) {
            return Some(app.processIdentifier());
        }
        let legacy_key = NSString::from_str(NSApplicationProcessIdentifier);
        let value: Option<Retained<NSObject>> = msg_send![&user_info, objectForKey: &*legacy_key];
        value
            .and_then(|obj| obj.downcast::<NSNumber>().ok())
            .map(|num| num.intValue())
    }
}

use objc2::msg_send;
use objc2::runtime::NSObject;

#[cfg(target_os = "macos")]
pub struct ScreenGeometry {
    pub display_id: u32,
    pub frame: objc2_foundation::NSRect,
    pub visible_frame: objc2_foundation::NSRect,
}

/// Unified typed `NSScreen` + `NSScreenNumber` reader on the main thread.
/// Caches the `"NSScreenNumber"` `NSString` key once per thread instead of
/// allocating per screen per call.
#[cfg(target_os = "macos")]
pub fn screen_geometries_on_main(mtm: objc2::MainThreadMarker) -> Vec<ScreenGeometry> {
    thread_local! {
        static SCREEN_NUMBER_KEY: Retained<NSString> = NSString::from_str("NSScreenNumber");
    }
    let mut out = Vec::new();
    objc2::rc::autoreleasepool(|_pool| {
        let screens = objc2_app_kit::NSScreen::screens(mtm);
        SCREEN_NUMBER_KEY.with(|key| {
            for screen in screens {
                let desc = screen.deviceDescription();
                let display_id = desc
                    .objectForKey(&**key)
                    .and_then(|obj| obj.downcast::<NSNumber>().ok())
                    .map(|num| num.unsignedIntValue())
                    .unwrap_or(0);
                out.push(ScreenGeometry {
                    display_id,
                    frame: screen.frame(),
                    visible_frame: screen.visibleFrame(),
                });
            }
        });
    });
    out
}

/// Per-display menu-bar top inset, in points, keyed by CG display id
/// (`NSScreenNumber`, the id in each screen's device description).
#[cfg(target_os = "macos")]
pub fn screen_top_insets() -> Vec<(u32, f64)> {
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return Vec::new();
    };
    screen_geometries_on_main(mtm)
        .into_iter()
        .filter(|s| s.display_id != 0)
        .map(|s| {
            // Both rects are in *global* (bottom-left origin) display space;
            // only their difference is screen-local.
            let bottom_inset = s.visible_frame.origin.y - s.frame.origin.y;
            let total_inset = s.frame.size.height - s.visible_frame.size.height;
            let top_inset = total_inset - bottom_inset;
            (s.display_id, top_inset.max(0.0))
        })
        .collect()
}

#[cfg(test)]
#[path = "tests/ns_workspace.rs"]
mod tests;
