//! CoreFoundation ownership, string interning, and zero-retain borrowed reads.
//!
//! Consolidates `CFRef<P>` RAII ownership, process-lifetime `&'static str`
//! interning, borrowed dictionary/array/number/string/UUID accessors, and the
//! run-loop pump behind one `macos::cf` seam.
//!
//! Every borrowed reader goes straight to CoreFoundation's C functions
//! (`CFDictionaryGetValue`, `CFGetTypeID`, `CFNumberGetValue`, …) without
//! `wrap_under_get_rule` retain/release churn or heap `String` conversions.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex, OnceLock};

pub use core_foundation_sys::array::{
    CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
};
pub use core_foundation_sys::base::{
    CFEqual, CFGetTypeID, CFRelease, CFRetain, CFTypeID, CFTypeRef,
};
pub use core_foundation_sys::dictionary::{
    kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFDictionaryCreate,
    CFDictionaryGetTypeID, CFDictionaryGetValue, CFDictionaryRef,
};
use core_foundation_sys::mach_port::CFMachPortRef;
use core_foundation_sys::number::{
    kCFBooleanFalse, kCFBooleanTrue, kCFNumberFloat64Type, kCFNumberSInt64Type, CFNumberGetTypeID,
    CFNumberGetValue, CFNumberRef, CFNumberType,
};
pub use core_foundation_sys::runloop::{
    kCFRunLoopCommonModes, kCFRunLoopDefaultMode, CFRunLoopAddSource, CFRunLoopGetCurrent,
    CFRunLoopRef, CFRunLoopRemoveSource, CFRunLoopRunInMode, CFRunLoopSourceContext,
    CFRunLoopSourceCreate, CFRunLoopSourceInvalidate, CFRunLoopSourceRef, CFRunLoopSourceSignal,
    CFRunLoopWakeUp,
};
pub use core_foundation_sys::socket::CFSocketRef;
use core_foundation_sys::string::{
    kCFStringEncodingUTF8, CFStringCreateWithBytes, CFStringGetCString, CFStringGetCStringPtr,
    CFStringGetLength, CFStringGetMaximumSizeForEncoding,
};
pub use core_foundation_sys::string::{CFStringGetTypeID, CFStringRef};
pub use core_foundation_sys::uuid::{CFUUIDCreateFromString, CFUUIDRef};

use accessibility_sys::{AXObserverRef, AXUIElementRef, AXValueRef};

/// A raw CF pointer type `CFRef` can own. One impl per pointer kind the daemon
/// holds; `release`/`retain` go through the `CFTypeRef` cast.
pub trait CFPtr: Copy {
    fn as_cf_type(self) -> CFTypeRef;
    fn is_null(self) -> bool;
}

macro_rules! impl_cf_ptr {
    ($ty:ty) => {
        impl CFPtr for $ty {
            fn as_cf_type(self) -> CFTypeRef {
                self as CFTypeRef
            }
            fn is_null(self) -> bool {
                self.is_null()
            }
        }
    };
}

macro_rules! impl_cf_const_ptr {
    ($ty:ty) => {
        impl CFPtr for $ty {
            fn as_cf_type(self) -> CFTypeRef {
                self as CFTypeRef
            }
            fn is_null(self) -> bool {
                self.is_null()
            }
        }
    };
}

impl_cf_ptr!(AXUIElementRef);
impl_cf_ptr!(AXObserverRef);
impl_cf_ptr!(AXValueRef);
impl_cf_ptr!(CFRunLoopSourceRef);
impl_cf_ptr!(CFRunLoopRef);
impl_cf_ptr!(CFMachPortRef);
impl_cf_ptr!(CFSocketRef);

impl_cf_const_ptr!(CFArrayRef);
impl_cf_const_ptr!(CFDictionaryRef);
impl_cf_const_ptr!(CFNumberRef);
impl_cf_const_ptr!(CFStringRef);
impl_cf_const_ptr!(CFUUIDRef);
impl_cf_const_ptr!(CFTypeRef);

/// Owns one +1 reference to a CoreFoundation object. `Drop` releases it;
/// `Clone` takes a second reference (retain). Hand `&*`-style `cf.ptr()`
/// to C APIs that only borrow for the call's duration.
pub struct CFRef<P: CFPtr> {
    ptr: P,
}

impl<P: CFPtr> CFRef<P> {
    /// Take ownership of a +1 the caller just created (Create/Copy/Retain
    /// result). `None` for null — a null has no reference to own, and the
    /// caller's null-check and the ownership handoff are the same act.
    ///
    /// # Safety
    /// `ptr` must be a valid CF object the caller owns a +1 reference to,
    /// or null.
    pub unsafe fn from_create(ptr: P) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        Some(Self { ptr })
    }

    /// Take ownership by retaining a reference the caller only borrowed
    /// (Get-rule results, AX notification payloads). `None` for null.
    ///
    /// # Safety
    /// `ptr` must be a valid CF object or null; the call retains it.
    pub unsafe fn from_get(ptr: P) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        CFRetain(ptr.as_cf_type());
        Some(Self { ptr })
    }

    /// The raw pointer, valid while `self` lives (and for any borrowed
    /// call that doesn't outlive it). Never null.
    pub fn ptr(&self) -> P {
        self.ptr
    }

    /// Give up ownership without releasing — the object now belongs to
    /// whatever consumes the raw pointer. Deliberate-leak escape hatch:
    /// every use should come with a comment saying who releases instead.
    fn into_raw(self) -> P {
        let ptr = self.ptr;
        std::mem::forget(self);
        ptr
    }
}

impl<P: CFPtr> Clone for CFRef<P> {
    fn clone(&self) -> Self {
        unsafe { CFRetain(self.ptr.as_cf_type()) };
        Self { ptr: self.ptr }
    }
}

impl<P: CFPtr> Drop for CFRef<P> {
    fn drop(&mut self) {
        unsafe { CFRelease(self.ptr.as_cf_type()) };
    }
}

/// An interned `CFStringRef` shared across every FFI call. The wrapper
/// exists only to make the raw pointer storable in the process-global
/// table: CF string objects are immutable and thread-safe, and the
/// interned entries never move.
struct Interned(CFStringRef);
unsafe impl Send for Interned {}
unsafe impl Sync for Interned {}

static TABLE: LazyLock<Mutex<HashMap<&'static str, Interned>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Create an owned `CFStringRef` from a UTF-8 `&str`.
pub fn cf_string_from_str(s: &str) -> Option<CFRef<CFStringRef>> {
    let ptr = unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as core_foundation_sys::base::CFIndex,
            kCFStringEncodingUTF8,
            0,
        )
    };
    unsafe { CFRef::from_create(ptr) }
}

/// Read a borrowed `CFStringRef` as UTF-8 without heap allocation when it
/// fits in `buf` (or exposes a fast C-string pointer).
///
/// # Safety
/// `s` must be null or a valid, unmutated `CFStringRef` that outlives the
/// returned `&str` (the `CFStringGetCStringPtr` fast path borrows directly
/// from `s`'s internal storage).
pub unsafe fn cf_string_as_utf8(s: CFStringRef, buf: &mut [u8]) -> Option<&str> {
    if s.is_null() {
        return None;
    }
    let c_ptr = CFStringGetCStringPtr(s, kCFStringEncodingUTF8);
    if !c_ptr.is_null() {
        return std::ffi::CStr::from_ptr(c_ptr).to_str().ok();
    }
    if buf.is_empty() {
        return None;
    }
    if CFStringGetCString(
        s,
        buf.as_mut_ptr().cast(),
        buf.len() as core_foundation_sys::base::CFIndex,
        kCFStringEncodingUTF8,
    ) != 0
    {
        std::ffi::CStr::from_ptr(buf.as_ptr().cast()).to_str().ok()
    } else {
        None
    }
}

/// Read a borrowed `CFStringRef` as UTF-8 `&str`, borrowing from `s` or
/// `buf` with zero heap allocation when it fits, and falling back to `owned`
/// (`String`) only if `s` exceeds `buf.len()`.
///
/// # Safety
/// `s` must be null or a valid, unmutated `CFStringRef` that outlives `'a`
/// (the `CFStringGetCStringPtr` fast path borrows directly from `s`'s internal
/// storage for lifetime `'a`).
pub unsafe fn cf_string_as_utf8_or_owned<'a>(
    s: CFStringRef,
    buf: &'a mut [u8],
    owned: &'a mut Option<String>,
) -> Option<&'a str> {
    if s.is_null() {
        return None;
    }
    let c_ptr = CFStringGetCStringPtr(s, kCFStringEncodingUTF8);
    if !c_ptr.is_null() {
        return std::ffi::CStr::from_ptr(c_ptr).to_str().ok();
    }
    if !buf.is_empty()
        && CFStringGetCString(
            s,
            buf.as_mut_ptr().cast(),
            buf.len() as core_foundation_sys::base::CFIndex,
            kCFStringEncodingUTF8,
        ) != 0
    {
        return std::ffi::CStr::from_ptr(buf.as_ptr().cast()).to_str().ok();
    }
    *owned = cf_string_to_string(s);
    owned.as_deref()
}

/// Read a borrowed `CFStringRef` as an owned Rust `String`. Returns `None` if
/// `s` is null or conversion fails.
///
/// # Safety
/// `s` must be null or a valid `CFStringRef`.
pub unsafe fn cf_string_to_string(s: CFStringRef) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let c_ptr = CFStringGetCStringPtr(s, kCFStringEncodingUTF8);
    if !c_ptr.is_null() {
        return Some(
            std::ffi::CStr::from_ptr(c_ptr)
                .to_string_lossy()
                .into_owned(),
        );
    }
    let len = CFStringGetLength(s);
    let max_size = CFStringGetMaximumSizeForEncoding(len, kCFStringEncodingUTF8) + 1;
    if max_size <= 0 {
        return None;
    }
    let mut buf = vec![0u8; max_size as usize];
    if CFStringGetCString(s, buf.as_mut_ptr().cast(), max_size, kCFStringEncodingUTF8) != 0 {
        let c_str = std::ffi::CStr::from_ptr(buf.as_ptr().cast());
        Some(c_str.to_string_lossy().into_owned())
    } else {
        None
    }
}

/// The `CFStringRef` for a string constant, interned for the process
/// lifetime. The entry leaks the +1 reference by design — the object's
/// lifetime matches the table's — for a string every future call reuses.
pub fn intern(name: &'static str) -> CFStringRef {
    let mut table = TABLE.lock().unwrap();
    if let Some(entry) = table.get(name) {
        return entry.0;
    }
    let raw = cf_string_from_str(name)
        .expect("CFStringCreateWithBytes failed")
        .into_raw();
    table.insert(name, Interned(raw));
    raw
}

/// Compare a borrowed `CFStringRef` against an interned `&'static str`
/// using `CFEqual`, without allocating or retaining. Returns `false` if
/// `cf` is null.
///
/// # Safety
/// `cf` must be null or a valid `CFTypeRef`/`CFStringRef`.
pub unsafe fn cf_string_eq_interned(cf: CFStringRef, name: &'static str) -> bool {
    if cf.is_null() {
        return false;
    }
    CFEqual(cf as CFTypeRef, intern(name) as CFTypeRef) != 0
}

/// CoreFoundation boolean singleton as a borrowed `CFTypeRef`.
pub fn cf_bool(value: bool) -> CFTypeRef {
    unsafe {
        if value {
            kCFBooleanTrue as CFTypeRef
        } else {
            kCFBooleanFalse as CFTypeRef
        }
    }
}

/// Whether `value` equals `kCFBooleanTrue`. Returns `false` for null.
///
/// # Safety
/// `value` must be null or a valid `CFTypeRef`.
pub unsafe fn is_cf_true(value: CFTypeRef) -> bool {
    !value.is_null() && CFEqual(value, kCFBooleanTrue as CFTypeRef) != 0
}

unsafe fn dict_get_typed(
    dict: CFDictionaryRef,
    key: &'static str,
    expected_type: CFTypeID,
) -> Option<CFTypeRef> {
    if dict.is_null() {
        return None;
    }
    let raw = CFDictionaryGetValue(dict, intern(key) as *const c_void);
    if raw.is_null() || CFGetTypeID(raw) != expected_type {
        return None;
    }
    Some(raw)
}

unsafe fn dict_get_number<T: Default>(
    dict: CFDictionaryRef,
    key: &'static str,
    number_type: CFNumberType,
) -> Option<T> {
    let raw = dict_get_typed(dict, key, CFNumberGetTypeID())?;
    let mut value = T::default();
    if CFNumberGetValue(
        raw as CFNumberRef,
        number_type,
        (&mut value as *mut T).cast(),
    ) {
        Some(value)
    } else {
        None
    }
}

/// Read an integer value from `dict` for `key` without retaining the
/// `CFNumber`. Returns `None` if `dict` is null, the key is missing, or
/// the value is not a `CFNumber`.
///
/// # Safety
/// `dict` must be null or a valid `CFDictionaryRef`.
pub unsafe fn dict_get_i64(dict: CFDictionaryRef, key: &'static str) -> Option<i64> {
    dict_get_number(dict, key, kCFNumberSInt64Type)
}

/// Read a floating-point value from `dict` for `key` without retaining the
/// `CFNumber`. Returns `None` if `dict` is null, the key is missing, or
/// the value is not a `CFNumber`.
///
/// # Safety
/// `dict` must be null or a valid `CFDictionaryRef`.
pub unsafe fn dict_get_f64(dict: CFDictionaryRef, key: &'static str) -> Option<f64> {
    dict_get_number(dict, key, kCFNumberFloat64Type)
}

/// Borrow a nested `CFDictionaryRef` from `dict` for `key` without
/// retaining. Returns `None` if `dict` is null, the key is missing, or
/// the value is not a `CFDictionary`.
///
/// # Safety
/// `dict` must be null or a valid `CFDictionaryRef`. The returned pointer
/// is borrowed from `dict` and must not outlive it.
pub unsafe fn dict_get_dict(dict: CFDictionaryRef, key: &'static str) -> Option<CFDictionaryRef> {
    dict_get_typed(dict, key, CFDictionaryGetTypeID()).map(|raw| raw as CFDictionaryRef)
}

/// Borrow a nested `CFArrayRef` from `dict` for `key` without retaining.
/// Returns `None` if `dict` is null, the key is missing, or the value is
/// not a `CFArray`.
///
/// # Safety
/// `dict` must be null or a valid `CFDictionaryRef`. The returned pointer
/// is borrowed from `dict` and must not outlive it.
pub unsafe fn dict_get_array(dict: CFDictionaryRef, key: &'static str) -> Option<CFArrayRef> {
    dict_get_typed(dict, key, CFArrayGetTypeID()).map(|raw| raw as CFArrayRef)
}

/// Borrow a `CFStringRef` from `dict` for `key` without retaining or
/// converting to a heap `String`. Returns `None` if `dict` is null, the
/// key is missing, or the value is not a `CFString`.
///
/// # Safety
/// `dict` must be null or a valid `CFDictionaryRef`. The returned pointer
/// is borrowed from `dict` and must not outlive it.
pub unsafe fn dict_get_cf_string(dict: CFDictionaryRef, key: &'static str) -> Option<CFStringRef> {
    dict_get_typed(dict, key, CFStringGetTypeID()).map(|raw| raw as CFStringRef)
}

/// Create an owned `CFUUIDRef` directly from a borrowed `CFStringRef`,
/// avoiding an intermediate Rust `String` allocation.
///
/// # Safety
/// `s` must be null or a valid `CFStringRef`.
pub unsafe fn uuid_from_cf_string(s: CFStringRef) -> Option<CFRef<CFUUIDRef>> {
    if s.is_null() {
        return None;
    }
    CFRef::from_create(CFUUIDCreateFromString(std::ptr::null(), s))
}

/// Run the current thread's `CFRunLoop` in `kCFRunLoopDefaultMode` for at
/// most `seconds`, returning after a single source is handled.
pub fn run_loop_pump(seconds: f64) {
    unsafe {
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, 1);
    }
}

extern "C" fn waker_perform(_info: *const c_void) {}

/// Thread-safe wakeup source for a `CFRunLoop` pumped via `run_loop_pump`.
/// `CFRunLoopWakeUp` alone does not cause `CFRunLoopRunInMode(..., true)` to
/// return early without a signaled source; pairing a version-0 `CFRunLoopSource`
/// (`CFRunLoopSourceSignal` + `CFRunLoopWakeUp`) wakes the pump immediately
/// even if signaled right before `run_loop_pump` is entered.
pub struct RunLoopWaker {
    run_loop: CFRef<CFRunLoopRef>,
    source: CFRef<CFRunLoopSourceRef>,
}

// SAFETY: `CFRunLoopSourceSignal` and `CFRunLoopWakeUp` are documented
// thread-safe in CoreFoundation, and both refs are retained for `Self`'s lifetime.
unsafe impl Send for RunLoopWaker {}
unsafe impl Sync for RunLoopWaker {}

impl RunLoopWaker {
    /// Attach a wakeup source to the current thread's `CFRunLoop`.
    pub fn for_current_thread() -> Option<Self> {
        unsafe {
            let run_loop = CFRef::from_get(CFRunLoopGetCurrent())?;
            let mut ctx = CFRunLoopSourceContext {
                version: 0,
                info: std::ptr::null_mut(),
                retain: None,
                release: None,
                copyDescription: None,
                equal: None,
                hash: None,
                schedule: None,
                cancel: None,
                perform: waker_perform,
            };
            let source = CFRef::from_create(CFRunLoopSourceCreate(std::ptr::null(), 0, &mut ctx))?;
            CFRunLoopAddSource(run_loop.ptr(), source.ptr(), kCFRunLoopCommonModes);
            Some(Self { run_loop, source })
        }
    }

    /// Signal the run loop to wake immediately from any thread.
    pub fn wake(&self) {
        unsafe {
            CFRunLoopSourceSignal(self.source.ptr());
            CFRunLoopWakeUp(self.run_loop.ptr());
        }
    }
}

impl Drop for RunLoopWaker {
    fn drop(&mut self) {
        unsafe {
            CFRunLoopSourceInvalidate(self.source.ptr());
        }
    }
}

static MAIN_RUN_LOOP_WAKER: OnceLock<RunLoopWaker> = OnceLock::new();

/// Install the main thread's `CFRunLoop` wakeup source for Headless mode.
pub fn install_main_run_loop_waker() {
    let _ = MAIN_RUN_LOOP_WAKER.get_or_init(|| {
        RunLoopWaker::for_current_thread().expect("main CFRunLoop waker initialization failed")
    });
}

/// Wake the Headless mode main `CFRunLoop` immediately; safe from any thread.
pub fn wake_main_run_loop() {
    if let Some(waker) = MAIN_RUN_LOOP_WAKER.get() {
        waker.wake();
    }
}

#[repr(C)]
struct DispatchQueueS {
    _opaque: [u8; 0],
}

#[repr(C)]
struct DispatchSourceS {
    _opaque: [u8; 0],
}

#[repr(C)]
struct DispatchSourceTypeS {
    _opaque: [u8; 0],
}

type DispatchSourceRef = *mut DispatchSourceS;

extern "C" {
    static _dispatch_main_q: DispatchQueueS;
    static _dispatch_source_type_signal: DispatchSourceTypeS;
    fn dispatch_async_f(
        queue: *const DispatchQueueS,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn dispatch_source_create(
        type_: *const DispatchSourceTypeS,
        handle: libc::uintptr_t,
        mask: std::ffi::c_ulong,
        queue: *const DispatchQueueS,
    ) -> DispatchSourceRef;
    fn dispatch_set_context(object: DispatchSourceRef, context: *mut c_void);
    fn dispatch_source_set_event_handler_f(
        source: DispatchSourceRef,
        handler: extern "C" fn(*mut c_void),
    );
    fn dispatch_source_set_cancel_handler_f(
        source: DispatchSourceRef,
        handler: extern "C" fn(*mut c_void),
    );
    fn dispatch_resume(object: DispatchSourceRef);
    fn dispatch_source_cancel(source: DispatchSourceRef);
    fn dispatch_release(object: DispatchSourceRef);
}

/// Schedule `work` asynchronously on GCD's main queue (`_dispatch_main_q`).
pub fn dispatch_main_async(work: extern "C" fn(*mut c_void)) {
    unsafe {
        dispatch_async_f(
            core::ptr::addr_of!(_dispatch_main_q),
            std::ptr::null_mut(),
            work,
        );
    }
}

/// Zero-thread GCD signal source bound to `_dispatch_main_q`.
/// Thread 0's `CFRunLoop` drains `_dispatch_main_q` in both UI mode and Headless mode.
pub struct SignalSource {
    source: DispatchSourceRef,
}

impl SignalSource {
    /// Install a `DISPATCH_SOURCE_TYPE_SIGNAL` source for `sig` on `_dispatch_main_q`.
    /// Sets `SIG_IGN` first so the default signal disposition never races GCD delivery.
    pub fn new<F>(sig: libc::c_int, handler: F) -> Option<Self>
    where
        F: FnMut() + Send + 'static,
    {
        extern "C" fn on_signal<F: FnMut() + Send + 'static>(ctx: *mut c_void) {
            // Dispatched serially on `_dispatch_main_q` (thread 0).
            let f = unsafe { &mut *(ctx as *mut F) };
            f();
        }
        extern "C" fn on_cancel<F: FnMut() + Send + 'static>(ctx: *mut c_void) {
            unsafe {
                drop(Box::from_raw(ctx as *mut F));
            }
        }
        unsafe {
            libc::signal(sig, libc::SIG_IGN);
            let source = dispatch_source_create(
                core::ptr::addr_of!(_dispatch_source_type_signal),
                sig as libc::uintptr_t,
                0,
                core::ptr::addr_of!(_dispatch_main_q),
            );
            if source.is_null() {
                return None;
            }
            let ctx = Box::into_raw(Box::new(handler)) as *mut c_void;
            dispatch_set_context(source, ctx);
            dispatch_source_set_event_handler_f(source, on_signal::<F>);
            dispatch_source_set_cancel_handler_f(source, on_cancel::<F>);
            dispatch_resume(source);
            Some(Self { source })
        }
    }
}

impl Drop for SignalSource {
    fn drop(&mut self) {
        unsafe {
            dispatch_source_cancel(self.source);
            dispatch_release(self.source);
        }
    }
}

#[cfg(test)]
#[path = "tests/cf.rs"]
mod tests;
