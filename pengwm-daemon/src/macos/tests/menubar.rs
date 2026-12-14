use objc2::runtime::Bool;

use super::layer::CaLayer;
use super::*;

#[test]
fn flipped_root_keeps_visible_strips_in_reading_order() {
    autoreleasepool(|_| {
        let root = CaLayer::new();
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(238.0, 400.0));
        root.set_frame(frame);
        // SAFETY: emulate the AppKit layer of the flipped dropdown view.
        unsafe {
            let _: () = msg_send![root.as_raw(), setGeometryFlipped: Bool::YES];
        }
        let viewport = CaLayer::row_viewport(frame);
        root.add_sublayer(&viewport);
        let strip = CaLayer::new();
        viewport.add_sublayer(&strip);
        let size = NSSize::new(frame.size.width, layout::ROW_TILE_HEIGHT);
        for scroll in [0.0, 25.5, 128.0] {
            viewport.set_bounds(NSRect::new(NSPoint::new(0.0, scroll), frame.size));
            for index in 0..4 {
                let y = index as f64 * layout::ROW_TILE_HEIGHT;
                strip.set_frame(NSRect::new(NSPoint::new(0.0, y), size));
                // SAFETY: both layers are in the same detached tree.
                let visible: NSRect = unsafe {
                    msg_send![strip.as_raw(), convertRect: NSRect::new(NSPoint::ZERO, size), toLayer: root.as_raw()]
                };
                assert_eq!(visible.origin.y, y - scroll);
            }
        }
    });
}
