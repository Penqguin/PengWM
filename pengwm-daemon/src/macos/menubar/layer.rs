//! Typed Core Animation (`CALayer` / `CATransaction`) helpers driven via
//! `msg_send!` so the daemon takes no new crate dependencies.

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{msg_send, Encoding, RefEncode};
use objc2_app_kit::{NSColor, NSView};
use objc2_foundation::{NSPoint, NSRect};

use crate::macos::{menubar_layout as layout, overlay};

const DROPDOWN_CAPSULE_ALPHA: f64 = 0.94;

#[repr(C)]
struct CGColor {
    _private: [u8; 0],
}

// SAFETY: `CGColorRef` is an opaque pointer to a `CGColor` struct.
unsafe impl RefEncode for CGColor {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
}

/// Typed wrapper around a live `CALayer` instance.
pub(super) struct CaLayer(Retained<AnyObject>);

impl CaLayer {
    pub(super) fn new() -> Self {
        let class = AnyClass::get(c"CALayer").expect("QuartzCore is linked through AppKit");
        // SAFETY: `+[CALayer layer]` returns a new autoreleased `CALayer`.
        Self(unsafe { msg_send![class, layer] })
    }

    pub(super) fn from_view(view: &NSView) -> Option<Self> {
        let layer: Option<Retained<AnyObject>> = unsafe { msg_send![view, layer] };
        layer.map(Self)
    }

    pub(super) fn row_viewport(frame: NSRect) -> Self {
        let layer = Self::new();
        layer.set_frame(frame);
        layer.set_masks_to_bounds(true);
        layer
    }

    /// Fill-only layer (hover pill or scroll thumb) that costs no backing store.
    pub(super) fn indicator(alpha: f64, radius: f64) -> Self {
        let layer = Self::new();
        layer.set_fill(&NSColor::colorWithWhite_alpha(1.0, alpha));
        unsafe {
            let _: () = msg_send![&*layer.0, setCornerRadius: radius];
        }
        layer.set_hidden(true);
        layer
    }

    #[cfg(test)]
    pub(super) fn as_raw(&self) -> &AnyObject {
        &self.0
    }

    pub(super) fn is_flipped(&self) -> bool {
        let flipped: Bool = unsafe { msg_send![&*self.0, isGeometryFlipped] };
        flipped.as_bool()
    }

    pub(super) fn add_sublayer(&self, child: &CaLayer) {
        unsafe {
            let _: () = msg_send![&*self.0, addSublayer: &*child.0];
        }
    }

    pub(super) fn remove_sublayers(&self) {
        unsafe {
            let _: () = msg_send![&*self.0, setSublayers: Option::<&AnyObject>::None];
        }
    }

    pub(super) fn set_frame(&self, frame: NSRect) {
        unsafe {
            let _: () = msg_send![&*self.0, setFrame: frame];
        }
    }

    pub(super) fn set_bounds(&self, bounds: NSRect) {
        unsafe {
            let _: () = msg_send![&*self.0, setBounds: bounds];
        }
    }

    pub(super) fn set_origin(&self, x: f64, y: f64) {
        unsafe {
            let mut frame: NSRect = msg_send![&*self.0, frame];
            if frame.origin.x != x || frame.origin.y != y {
                frame.origin = NSPoint::new(x, y);
                let _: () = msg_send![&*self.0, setFrame: frame];
            }
        }
    }

    pub(super) fn set_scale(&self, scale: f64) {
        unsafe {
            let _: () = msg_send![&*self.0, setContentsScale: scale];
        }
    }

    pub(super) fn set_hidden(&self, hidden: bool) {
        unsafe {
            let _: () = msg_send![&*self.0, setHidden: Bool::new(hidden)];
        }
    }

    pub(super) fn set_masks_to_bounds(&self, masks: bool) {
        unsafe {
            let _: () = msg_send![&*self.0, setMasksToBounds: Bool::new(masks)];
        }
    }

    pub(super) fn set_contents(&self, contents: Option<&AnyObject>) {
        unsafe {
            let _: () = msg_send![&*self.0, setContents: contents];
        }
    }

    pub(super) fn set_fill(&self, color: &NSColor) {
        // SAFETY: `-[NSColor CGColor]` is valid for the current autorelease pool and
        // `-[CALayer setBackgroundColor:]` retains it.
        unsafe {
            let cg: *const CGColor = msg_send![color, CGColor];
            let _: () = msg_send![&*self.0, setBackgroundColor: cg];
        }
    }

    /// Apply the dark translucent capsule of ADR-0012/0015 as layer properties.
    pub(super) fn style_capsule(&self) {
        let fill = overlay::capsule_bg_color(DROPDOWN_CAPSULE_ALPHA);
        let border = overlay::capsule_border_color();
        self.set_fill(&fill);
        self.set_masks_to_bounds(true);
        unsafe {
            let _: () = msg_send![&*self.0, setCornerRadius: layout::CORNER_RADIUS];
            let _: () = msg_send![&*self.0, setBorderWidth: 1.0f64];
            let border_cg: *const CGColor = msg_send![&*border, CGColor];
            let _: () = msg_send![&*self.0, setBorderColor: border_cg];
        }
    }

    /// Undo [`Self::style_capsule`] so the direct-draw fallback is not painted twice.
    pub(super) fn reset_capsule(&self) {
        unsafe {
            let _: () = msg_send![&*self.0, setBackgroundColor: std::ptr::null::<CGColor>()];
            let _: () = msg_send![&*self.0, setBorderWidth: 0.0f64];
            let _: () = msg_send![&*self.0, setCornerRadius: 0.0f64];
        }
    }

    pub(super) fn place_indicator(&self, frame: Option<NSRect>) {
        match frame {
            Some(frame) => {
                self.set_frame(frame);
                self.set_hidden(false);
            }
            None => self.set_hidden(true),
        }
    }
}

/// Core Animation animates most layer property changes implicitly; the dropdown
/// must move and swap strips immediately.
pub(super) fn without_implicit_animations<R>(f: impl FnOnce() -> R) -> R {
    let class = AnyClass::get(c"CATransaction");
    if let Some(class) = class {
        unsafe {
            let _: () = msg_send![class, begin];
            let _: () = msg_send![class, setDisableActions: Bool::YES];
        }
    }
    let result = f();
    if let Some(class) = class {
        unsafe {
            let _: () = msg_send![class, commit];
        }
    }
    result
}
