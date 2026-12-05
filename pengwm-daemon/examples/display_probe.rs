//! Display-geometry probe (diagnostic tool, read-only). Prints, for every
//! live display: the daemon's own `active_displays()` view (inset-clamped
//! AX space), the raw CG bounds, the AppKit `NSScreen` frames, and the
//! per-display top insets the WM folds into tiling. Run from the repo root:
//! `cargo run -p pengwm-daemon --example display_probe`

use pengwm_daemon::macos::cg_display::{
    active_displays, primary_display_id, raw_display_snapshots,
};

fn main() {
    let snapshots = raw_display_snapshots();
    let ids: Vec<u32> = snapshots.iter().map(|s| s.id).collect();
    println!("raw_display_snapshots() ids: {ids:?}");
    for snap in &snapshots {
        println!(
            "raw CG bounds id={}: origin={:?} size={:?} appkit_inset={}px",
            snap.id, snap.raw_origin, snap.raw_size, snap.appkit_inset
        );
    }

    println!("---- daemon view (inset-clamped AX space) ----");
    for info in active_displays() {
        println!(
            "active_display id={}: origin={:?} size={:?}",
            info.id, info.origin, info.size
        );
    }

    println!("---- NSWindow side: NSScreen frames + NSScreenNumber ----");
    crate_ns_screens();

    println!("---- AppKit visibleFrame top insets (the menu-bar math) ----");
    for (id, inset) in pengwm_daemon::macos::ns_workspace::screen_top_insets() {
        println!("top inset id={}: {}px", id, inset);
    }

    println!("---- primary ----");
    println!("CGMainDisplayID: {:?}", primary_display_id());
}

fn crate_ns_screens() {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, NSObject};
    objc2::rc::autoreleasepool(|_| {
        let cls = match AnyClass::get(c"NSScreen") {
            Some(c) => c,
            None => {
                println!("NSScreen class not found?!");
                return;
            }
        };
        unsafe {
            let screens: *mut NSObject = msg_send![cls, screens];
            if screens.is_null() {
                println!("NSScreen.screens returned nil — AppKit not initialized?");
                return;
            }
            let keys: usize = 0;
            let _ = keys;
            let count: usize = msg_send![&*screens, count];
            for i in 0..count {
                let screen: *mut AnyObject = msg_send![&*screens, objectAtIndex: i];
                if screen.is_null() {
                    continue;
                }
                let desc: *mut AnyObject = msg_send![&*screen, deviceDescription];
                if desc.is_null() {
                    continue;
                }
                let key = objc2_foundation::NSString::from_str("NSScreenNumber");
                let value: Option<objc2::rc::Retained<objc2_foundation::NSNumber>> =
                    msg_send![desc, objectForKey: &*key];
                let Some(num) = value else {
                    println!("screen #{i}: no NSScreenNumber");
                    continue;
                };
                let display_id: u32 = msg_send![&num, unsignedIntValue];
                let frame: objc2_foundation::NSRect = msg_send![&*screen, frame];
                let visible: objc2_foundation::NSRect = msg_send![&*screen, visibleFrame];
                println!(
                    "screen #{i} (NSScreenNumber {}): frame origin=({:?}) size=({:?})  visibleFrame origin=({:?}) size=({:?})",
                    display_id,
                    (frame.origin.x, frame.origin.y),
                    (frame.size.width, frame.size.height),
                    (visible.origin.x, visible.origin.y),
                    (visible.size.width, visible.size.height)
                );
            }
        }
    });
}
