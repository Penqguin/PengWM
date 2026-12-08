use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{mpsc, Arc};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSNumber, NSString};

use crate::adapter::AppIdentity;
use crate::event_loop::DaemonEvent;

#[allow(non_upper_case_globals)]
static NSApplicationProcessIdentifier: &str = "NSApplicationProcessIdentifier";

pub fn observe(event_tx: mpsc::SyncSender<DaemonEvent>) {
    // NSWorkspace notifications are posted to the workspace's own
    // notification center, NOT the default notification center.
    let ws = NSWorkspace::sharedWorkspace();
    let center = ws.notificationCenter();

    let ctx = Box::into_raw(Box::new(event_tx)) as *mut c_void;

    unsafe {
        add_observer(&center, ctx, NSWorkspaceDidLaunchApplicationNotification, 0);
        add_observer(
            &center,
            ctx,
            NSWorkspaceDidActivateApplicationNotification,
            1,
        );
        add_observer(
            &center,
            ctx,
            NSWorkspaceDidTerminateApplicationNotification,
            2,
        );
        add_wake_observer(&center, ctx, NSWorkspaceDidWakeNotification);
        add_wake_observer(&center, ctx, NSWorkspaceScreensDidWakeNotification);
        add_space_observer(&center, ctx, NSWorkspaceActiveSpaceDidChangeNotification);
    }
}

use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
    NSWorkspaceApplicationKey, NSWorkspaceDidActivateApplicationNotification,
    NSWorkspaceDidLaunchApplicationNotification, NSWorkspaceDidTerminateApplicationNotification,
    NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidWakeNotification,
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

fn add_observer(center: &NSNotificationCenter, ctx: *mut c_void, name: &NSString, event_type: u8) {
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
                let tx = unsafe { &*(ctx as *const mpsc::SyncSender<DaemonEvent>) };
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

    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
    };
    std::mem::forget(token);
}

/// Wake notifications carry no pid — they just mean "resync everything".
fn add_wake_observer(center: &NSNotificationCenter, ctx: *mut c_void, name: &NSString) {
    let block = RcBlock::new(move |_notification: NonNull<NSNotification>| {
        log::info!("NSWorkspace wake notification — resyncing");
        let tx = unsafe { &*(ctx as *const mpsc::SyncSender<DaemonEvent>) };
        if tx.try_send(DaemonEvent::SystemWoke).is_ok() {
            crate::ui::wake_main_loop();
        }
    });

    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
    };
    std::mem::forget(token);
}

/// A native-Space switch carries no pid — it forces the Space gate's
/// detector refresh (ADR-0007) without waiting for the tick poll.
fn add_space_observer(center: &NSNotificationCenter, ctx: *mut c_void, name: &NSString) {
    let block = RcBlock::new(move |_notification: NonNull<NSNotification>| {
        let tx = unsafe { &*(ctx as *const mpsc::SyncSender<DaemonEvent>) };
        if tx.try_send(DaemonEvent::SpaceChanged).is_ok() {
            crate::ui::wake_main_loop();
        }
    });

    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
    };
    std::mem::forget(token);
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
mod tests {
    use super::*;

    #[test]
    fn process_identifier_constant() {
        assert_eq!(
            NSApplicationProcessIdentifier,
            "NSApplicationProcessIdentifier"
        );
    }

    #[test]
    fn observe_function_signature() {
        fn _type_check(_f: fn(mpsc::SyncSender<DaemonEvent>)) {}
        _type_check(observe);
    }

    #[test]
    fn extract_pid_reads_ns_workspace_application_key() {
        objc2::rc::autoreleasepool(|_| {
            use objc2_foundation::NSDictionary;
            let app = NSRunningApplication::currentApplication();
            let expected_pid = app.processIdentifier();
            let user_info: Retained<NSDictionary> = unsafe {
                let obj: &objc2::runtime::AnyObject =
                    &*(&*app as *const NSRunningApplication as *const objc2::runtime::AnyObject);
                let key = objc2::runtime::ProtocolObject::from_ref(NSWorkspaceApplicationKey);
                NSDictionary::dictionaryWithObject_forKey(obj, key)
            };
            let notif = unsafe {
                NSNotification::notificationWithName_object_userInfo(
                    NSWorkspaceDidActivateApplicationNotification,
                    None,
                    Some(&user_info),
                )
            };
            assert_eq!(extract_pid(&notif), Some(expected_pid));
        });
    }

    #[test]
    fn extract_pid_reads_legacy_ns_application_process_identifier() {
        objc2::rc::autoreleasepool(|_| {
            use objc2_foundation::NSDictionary;
            let num = NSNumber::new_i32(4321);
            let key = NSString::from_str(NSApplicationProcessIdentifier);
            let user_info: Retained<NSDictionary> = unsafe {
                let obj: &objc2::runtime::AnyObject =
                    &*(&*num as *const NSNumber as *const objc2::runtime::AnyObject);
                let key_proto = objc2::runtime::ProtocolObject::from_ref(&*key);
                NSDictionary::dictionaryWithObject_forKey(obj, key_proto)
            };
            let notif = unsafe {
                NSNotification::notificationWithName_object_userInfo(
                    NSWorkspaceDidActivateApplicationNotification,
                    None,
                    Some(&user_info),
                )
            };
            assert_eq!(extract_pid(&notif), Some(4321));
        });
    }

    #[test]
    fn extract_pid_returns_none_when_key_missing_or_wrong_type() {
        objc2::rc::autoreleasepool(|_| {
            use objc2_foundation::NSDictionary;
            let notif_empty = unsafe {
                NSNotification::notificationWithName_object_userInfo(
                    NSWorkspaceDidActivateApplicationNotification,
                    None,
                    None,
                )
            };
            assert_eq!(extract_pid(&notif_empty), None);

            let unrelated_val = NSString::from_str("not-a-pid");
            let wrong_key = NSString::from_str(NSApplicationProcessIdentifier);
            let user_info: Retained<NSDictionary> = unsafe {
                let obj: &objc2::runtime::AnyObject =
                    &*(&*unrelated_val as *const NSString as *const objc2::runtime::AnyObject);
                let key_proto = objc2::runtime::ProtocolObject::from_ref(&*wrong_key);
                NSDictionary::dictionaryWithObject_forKey(obj, key_proto)
            };
            let notif_wrong = unsafe {
                NSNotification::notificationWithName_object_userInfo(
                    NSWorkspaceDidActivateApplicationNotification,
                    None,
                    Some(&user_info),
                )
            };
            assert_eq!(extract_pid(&notif_wrong), None);
        });
    }

    #[test]
    fn event_ctors() {
        assert!(matches!(
            DaemonEvent::AppLaunched(42),
            DaemonEvent::AppLaunched(42)
        ));
        assert!(matches!(
            DaemonEvent::AppActivated(42),
            DaemonEvent::AppActivated(42)
        ));
        assert!(matches!(
            DaemonEvent::AppTerminated(42),
            DaemonEvent::AppTerminated(42)
        ));
    }
}
