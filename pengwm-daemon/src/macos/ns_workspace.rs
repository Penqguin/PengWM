use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::{mpsc, Arc};

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSApplicationDidChangeScreenParametersNotification,
    NSRunningApplication, NSScreen, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
    NSWorkspaceApplicationKey, NSWorkspaceDidActivateApplicationNotification,
    NSWorkspaceDidLaunchApplicationNotification, NSWorkspaceDidTerminateApplicationNotification,
    NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidWakeNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSNumber, NSRect, NSString};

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
                    add_app_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceDidLaunchApplicationNotification,
                        DaemonEvent::AppLaunched,
                    ),
                ),
                (
                    center.clone(),
                    add_app_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceDidActivateApplicationNotification,
                        DaemonEvent::AppActivated,
                    ),
                ),
                (
                    center.clone(),
                    add_app_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceDidTerminateApplicationNotification,
                        DaemonEvent::AppTerminated,
                    ),
                ),
                (
                    center.clone(),
                    add_event_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceDidWakeNotification,
                        || {
                            log::info!("NSWorkspace wake notification — resyncing");
                            DaemonEvent::SystemWoke
                        },
                    ),
                ),
                (
                    center.clone(),
                    add_event_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceScreensDidWakeNotification,
                        || {
                            log::info!("NSWorkspace wake notification — resyncing");
                            DaemonEvent::SystemWoke
                        },
                    ),
                ),
                (
                    center.clone(),
                    add_event_observer(
                        &center,
                        Arc::clone(&tx),
                        NSWorkspaceActiveSpaceDidChangeNotification,
                        || DaemonEvent::SpaceChanged,
                    ),
                ),
                // AppKit screen parameter changes (menu-bar auto-hide, Dock resize)
                // are posted on the default notification center.
                {
                    let token = add_event_observer(
                        &default_center,
                        tx,
                        NSApplicationDidChangeScreenParametersNotification,
                        || DaemonEvent::DisplayReconfigured,
                    );
                    (default_center, token)
                },
            ]
        };

        WorkspaceObserverGuard { observers }
    })
}

pub fn running_app_pids() -> Vec<i32> {
    objc2::rc::autoreleasepool(|_pool| {
        let ws = NSWorkspace::sharedWorkspace();
        ws.runningApplications()
            .into_iter()
            .filter(|app| app.activationPolicy() == NSApplicationActivationPolicy::Regular)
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

/// One scan of `runningApplications`, answering every pid's identity at once.
pub fn running_app_identities() -> HashMap<i32, AppIdentity> {
    objc2::rc::autoreleasepool(|_pool| {
        let ws = NSWorkspace::sharedWorkspace();
        ws.runningApplications()
            .into_iter()
            .map(|app| (app.processIdentifier(), identity_from_running_app(&app)))
            .collect()
    })
}

fn send_and_wake(tx: &mpsc::SyncSender<DaemonEvent>, event: DaemonEvent) {
    if tx.try_send(event).is_ok() {
        crate::ui::wake_main_loop();
    }
}

fn add_notification_observer(
    center: &NSNotificationCenter,
    name: &NSString,
    handler: impl Fn(&NSNotification) + 'static,
) -> ObserverToken {
    let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
        // One pool per notification: the block runs on the daemon's main
        // CFRunLoop thread, which has no NSApplication event loop to drain
        // autorelease pools — without this, AppKit/Foundation temporaries
        // from every notification accumulate as reachable memory forever.
        objc2::rc::autoreleasepool(|_pool| {
            let notif = unsafe { notification.as_ref() };
            handler(notif);
        });
    });

    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) }
}

fn add_app_observer(
    center: &NSNotificationCenter,
    tx: Arc<mpsc::SyncSender<DaemonEvent>>,
    name: &NSString,
    make_event: fn(i32) -> DaemonEvent,
) -> ObserverToken {
    add_notification_observer(center, name, move |notif| {
        if let Some(pid) = extract_pid(notif) {
            let event = make_event(pid);
            log::debug!("NSWorkspace notification: {:?}", event);
            send_and_wake(&tx, event);
        } else {
            log::warn!("NSWorkspace notification missing app PID in userInfo");
        }
    })
}

fn add_event_observer(
    center: &NSNotificationCenter,
    tx: Arc<mpsc::SyncSender<DaemonEvent>>,
    name: &NSString,
    make_event: impl Fn() -> DaemonEvent + 'static,
) -> ObserverToken {
    add_notification_observer(center, name, move |_| {
        send_and_wake(&tx, make_event());
    })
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

pub struct ScreenGeometry {
    pub display_id: u32,
    pub frame: NSRect,
    pub visible_frame: NSRect,
}

/// Unified typed `NSScreen` + `NSScreenNumber` reader on the main thread.
/// Caches the `"NSScreenNumber"` `NSString` key once per thread instead of
/// allocating per screen per call.
pub fn screen_geometries_on_main(mtm: objc2::MainThreadMarker) -> Vec<ScreenGeometry> {
    thread_local! {
        static SCREEN_NUMBER_KEY: Retained<NSString> = NSString::from_str("NSScreenNumber");
    }
    let mut out = Vec::new();
    objc2::rc::autoreleasepool(|_pool| {
        let screens = NSScreen::screens(mtm);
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

/// Per-display menu-bar top inset, in points, keyed by CG display id (`NSScreenNumber`).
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
