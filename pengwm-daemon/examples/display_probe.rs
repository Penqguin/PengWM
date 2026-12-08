//! Display-geometry probe (diagnostic tool, read-only). Prints, for every
//! live display: the daemon's resolved display view (inset-clamped
//! AX space), the raw CG bounds, the AppKit `NSScreen` frames, and the
//! per-display top insets the WM folds into tiling. Run from the repo root:
//! `cargo run -p pengwm-daemon --example display_probe`

use pengwm_daemon::macos::cg_display::{
    primary_display_id, raw_display_snapshots, DisplayGeometryTracker,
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
    for info in DisplayGeometryTracker::new().resolve(&snapshots) {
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
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        println!("not on main thread — NSScreen unavailable");
        return;
    };
    for (i, screen) in pengwm_daemon::macos::ns_workspace::screen_geometries_on_main(mtm)
        .into_iter()
        .enumerate()
    {
        println!(
            "screen #{i} (NSScreenNumber {}): frame origin=({:?}) size=({:?})  visibleFrame origin=({:?}) size=({:?})",
            screen.display_id,
            (screen.frame.origin.x, screen.frame.origin.y),
            (screen.frame.size.width, screen.frame.size.height),
            (screen.visible_frame.origin.x, screen.visible_frame.origin.y),
            (screen.visible_frame.size.width, screen.visible_frame.size.height)
        );
    }
}
