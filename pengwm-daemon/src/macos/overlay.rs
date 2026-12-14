//! Shared AppKit helpers for CPU-drawn dark translucent overlay surfaces
//! (`menubar` dropdown and `hud` workspace pills).

use objc2::rc::Retained;
use objc2_app_kit::{NSBezierPath, NSColor, NSWindow, NSWindowCollectionBehavior};
use objc2_foundation::{NSPoint, NSRect, NSSize};

const CAPSULE_RGB: (f64, f64, f64) = (28.0 / 255.0, 28.0 / 255.0, 30.0 / 255.0);
const CAPSULE_BORDER_ALPHA: f64 = 0.14;

pub(crate) fn capsule_bg_color(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(CAPSULE_RGB.0, CAPSULE_RGB.1, CAPSULE_RGB.2, alpha)
}

pub(crate) fn capsule_border_color() -> Retained<NSColor> {
    NSColor::colorWithWhite_alpha(1.0, CAPSULE_BORDER_ALPHA)
}

pub(crate) fn fill_capsule(
    bounds: NSRect,
    fill_alpha: f64,
    corner_radius: f64,
) -> Retained<NSBezierPath> {
    capsule_bg_color(fill_alpha).setFill();
    let capsule = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        bounds,
        corner_radius,
        corner_radius,
    );
    capsule.fill();
    capsule
}

pub(crate) fn stroke_capsule_border(bounds: NSRect, corner_radius: f64) {
    if bounds.size.width <= 1.0 || bounds.size.height <= 1.0 {
        return;
    }
    let stroke_rect = NSRect::new(
        NSPoint::new(bounds.origin.x + 0.5, bounds.origin.y + 0.5),
        NSSize::new(bounds.size.width - 1.0, bounds.size.height - 1.0),
    );
    let border_radius = (corner_radius - 0.5).max(0.0);
    capsule_border_color().setStroke();
    let outline = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        stroke_rect,
        border_radius,
        border_radius,
    );
    outline.setLineWidth(1.0);
    outline.stroke();
}

/// Configure common borderless floating overlay properties on an `NSWindow` or `NSPanel`.
pub(crate) fn configure_overlay_window(window: &NSWindow, level: isize) {
    // SAFETY: `Retained<Window>` owns the sole +1 reference; prevent AppKit from
    // sending an extra `-release` when `close()` tears down the backing store.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(false);
    window.setLevel(level);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
}
