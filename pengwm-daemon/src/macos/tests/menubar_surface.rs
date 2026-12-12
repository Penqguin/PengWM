use super::*;
use objc2_app_kit::{NSBezierPath, NSColor};

#[test]
fn strips_start_at_the_top_and_clear_on_reuse() {
    assert!(IoSurface::new(0, 8).is_none());
    let mut strip = IoSurface::new(8, 8).unwrap();
    let alpha = |surface: &IoSurface| {
        let raw = surface.owned.ptr().cast_mut();
        // SAFETY: the owned 8x8 BGRA surface is locked during these reads.
        unsafe {
            assert_eq!(IOSurfaceLock(raw, 0, std::ptr::null_mut()), 0);
            let pixels = IOSurfaceGetBaseAddress(raw).cast::<u8>();
            let stride = IOSurfaceGetBytesPerRow(raw);
            assert!(!pixels.is_null() && stride >= 32);
            let first_column: [u8; 8] = std::array::from_fn(|y| *pixels.add(y * stride + 3));
            assert_eq!(IOSurfaceUnlock(raw, 0, std::ptr::null_mut()), 0);
            first_column
        }
    };
    assert!(strip.paint(2.0, || {
        NSColor::whiteColor().setFill();
        NSBezierPath::fillRect(NSRect::new(NSPoint::ZERO, NSSize::new(4.0, 1.0)));
    }));
    assert_eq!(alpha(&strip), [255, 255, 0, 0, 0, 0, 0, 0]);
    assert!(strip.paint(2.0, || {}));
    assert_eq!(alpha(&strip), [0; 8]);
}
