//! CPU-painted dropdown strips shared with Core Animation.
use crate::macos::cf::{
    kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFDictionaryCreate,
    CFDictionaryRef, CFRef, CFStringRef, CFTypeRef,
};
use core_foundation_sys::number::{kCFNumberSInt32Type, CFNumberCreate};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{msg_send, ClassType, Encoding, RefEncode};
use objc2_app_kit::NSGraphicsContext;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::ffi::c_void;

#[repr(C)]
struct CGContext {
    _private: [u8; 0],
}

// SAFETY: `CGContextRef` is an opaque pointer to a `CGContext` struct.
unsafe impl RefEncode for CGContext {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGContext", &[]));
}

const PIXEL_FORMAT_BGRA: i32 = u32::from_be_bytes(*b"BGRA") as i32;
// `kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little`.
const BITMAP_INFO_BGRA_PREMULTIPLIED: u32 = 2 | (2 << 12);

#[link(name = "IOSurface", kind = "framework")]
extern "C" {
    static kIOSurfaceWidth: CFStringRef;
    static kIOSurfaceHeight: CFStringRef;
    static kIOSurfaceBytesPerElement: CFStringRef;
    static kIOSurfacePixelFormat: CFStringRef;
    fn IOSurfaceCreate(properties: CFDictionaryRef) -> *mut c_void;
    fn IOSurfaceIsInUse(buffer: *mut c_void) -> u8;
    fn IOSurfaceLock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(buffer: *mut c_void) -> *mut c_void;
    fn IOSurfaceGetBytesPerRow(buffer: *mut c_void) -> usize;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGColorSpaceSRGB: CFStringRef;
    fn CGColorSpaceCreateWithName(name: CFStringRef) -> *mut c_void;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut CGContext;
    fn CGContextClearRect(context: *mut CGContext, rect: NSRect);
    fn CGContextTranslateCTM(context: *mut CGContext, tx: f64, ty: f64);
    fn CGContextScaleCTM(context: *mut CGContext, sx: f64, sy: f64);
    fn CGContextRelease(context: *mut CGContext);
}

/// A BGRA `IOSurface` that Core Animation presents without copying. The pixels
/// live in one shared allocation, which is what keeps resident strips cheap.
pub(super) struct IoSurface {
    owned: CFRef<CFTypeRef>,
    width_px: usize,
    height_px: usize,
}

impl IoSurface {
    pub(super) fn new(width_px: usize, height_px: usize) -> Option<Self> {
        let width = i32::try_from(width_px).ok()?;
        let height = i32::try_from(height_px).ok()?;
        if width == 0 || height == 0 {
            return None;
        }
        // SAFETY: the framework keys are CFStrings. The dictionary retains
        // each CFNumber until IOSurfaceCreate has read the properties.
        let owned = unsafe {
            let keys = [
                kIOSurfaceWidth,
                kIOSurfaceHeight,
                kIOSurfaceBytesPerElement,
                kIOSurfacePixelFormat,
            ];
            let number = |value: i32| {
                CFRef::from_create(CFNumberCreate(
                    std::ptr::null(),
                    kCFNumberSInt32Type,
                    (&raw const value).cast(),
                ))
            };
            let values = [
                number(width)?,
                number(height)?,
                number(4)?,
                number(PIXEL_FORMAT_BGRA)?,
            ];
            let pointers = values.each_ref().map(|n| n.ptr().cast());
            let props = CFRef::from_create(CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr().cast(),
                pointers.as_ptr(),
                keys.len() as isize,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            ))?;
            CFRef::from_create(IOSurfaceCreate(props.ptr()).cast_const())?
        };
        Some(Self {
            owned,
            width_px,
            height_px,
        })
    }

    pub(super) fn as_object(&self) -> &AnyObject {
        // SAFETY: `IOSurfaceRef` is a toll-free Objective-C object (`IOSurface`).
        unsafe { &*self.owned.ptr().cast::<AnyObject>() }
    }

    /// Never overwrite a strip still being read by the compositor.
    pub(super) fn paint(&mut self, scale: f64, draw: impl FnOnce()) -> bool {
        // SAFETY: owned retains a valid IOSurface for each operation. A new
        // allocation replaces an in-flight surface before any CPU writes.
        unsafe {
            if IOSurfaceIsInUse(self.owned.ptr().cast_mut()) != 0 {
                let Some(next) = Self::new(self.width_px, self.height_px) else {
                    return false;
                };
                *self = next;
            }
            let raw = self.owned.ptr().cast_mut();
            if IOSurfaceLock(raw, 0, std::ptr::null_mut()) != 0 {
                return false;
            }
            let painted = autoreleasepool(|_| self.draw_locked(raw, scale, draw));
            let unlocked = IOSurfaceUnlock(raw, 0, std::ptr::null_mut());
            unlocked == 0 && painted.is_some()
        }
    }

    /// Caller holds the write lock until all graphics objects are released.
    unsafe fn draw_locked(&self, raw: *mut c_void, scale: f64, draw: impl FnOnce()) -> Option<()> {
        let space = CFRef::from_create(CGColorSpaceCreateWithName(kCGColorSpaceSRGB).cast_const())?;
        let data = IOSurfaceGetBaseAddress(raw);
        let stride = IOSurfaceGetBytesPerRow(raw);
        if data.is_null() || stride < self.width_px * 4 {
            return None;
        }
        let context = CGBitmapContextCreate(
            data,
            self.width_px,
            self.height_px,
            8,
            stride,
            space.ptr().cast_mut(),
            BITMAP_INFO_BGRA_PREMULTIPLIED,
        );
        if context.is_null() {
            return None;
        }
        CGContextClearRect(
            context,
            NSRect::new(
                NSPoint::ZERO,
                NSSize::new(self.width_px as f64, self.height_px as f64),
            ),
        );
        CGContextTranslateCTM(context, 0.0, self.height_px as f64);
        CGContextScaleCTM(context, scale, -scale);
        let graphics: Option<Retained<NSGraphicsContext>> = msg_send![
            NSGraphicsContext::class(), graphicsContextWithCGContext: context, flipped: Bool::YES
        ];
        CGContextRelease(context);
        let graphics = graphics?;
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&graphics));
        draw();
        NSGraphicsContext::restoreGraphicsState_class();
        Some(())
    }
}

#[cfg(test)]
#[path = "../tests/menubar_surface.rs"]
mod tests;
