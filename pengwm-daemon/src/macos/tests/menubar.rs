use super::*;

#[test]
fn flipped_root_keeps_visible_strips_in_reading_order() {
    autoreleasepool(|_| {
        let root = ca_layer();
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(238.0, 400.0));
        set_layer_frame(&root, frame);
        // SAFETY: emulate the AppKit layer of the flipped dropdown view.
        unsafe {
            let _: () = msg_send![&*root, setGeometryFlipped: Bool::YES];
        }
        let viewport = row_viewport(frame);
        add_sublayer(&root, &viewport);
        let strip = ca_layer();
        add_sublayer(&viewport, &strip);
        let size = NSSize::new(frame.size.width, layout::ROW_TILE_HEIGHT);
        for scroll in [0.0, 25.5, 128.0] {
            set_layer_bounds(
                &viewport,
                NSRect::new(NSPoint::new(0.0, scroll), frame.size),
            );
            for index in 0..4 {
                let y = index as f64 * layout::ROW_TILE_HEIGHT;
                set_layer_frame(&strip, NSRect::new(NSPoint::new(0.0, y), size));
                // SAFETY: both layers are in the same detached tree.
                let visible: NSRect = unsafe {
                    msg_send![&*strip, convertRect: NSRect::new(NSPoint::ZERO, size), toLayer: &*root]
                };
                assert_eq!(visible.origin.y, y - scroll);
            }
        }
    });
}
