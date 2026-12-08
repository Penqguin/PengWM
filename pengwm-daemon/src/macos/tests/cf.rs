use super::*;
use core_foundation_sys::array::{kCFTypeArrayCallBacks, CFArrayCreate};
use core_foundation_sys::number::CFNumberCreate;

// A stand-in pointer type for tests: CFRef's logic over P is pointer
// plumbing, but the real types are opaque C objects with side effects.
// Asserting the plumbing needs a fake — this one does nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FakePtr(*mut u8);
impl CFPtr for FakePtr {
    fn as_cf_type(self) -> CFTypeRef {
        self.0 as CFTypeRef
    }
    fn is_null(self) -> bool {
        self.0.is_null()
    }
}

#[test]
fn null_create_yields_none() {
    let r: Option<CFRef<FakePtr>> = unsafe { CFRef::from_create(FakePtr(std::ptr::null_mut())) };
    assert!(r.is_none());
    let r: Option<CFRef<FakePtr>> = unsafe { CFRef::from_get(FakePtr(std::ptr::null_mut())) };
    assert!(r.is_none());
}

#[test]
fn create_owns_into_raw_escapes_the_release() {
    let fake = FakePtr(0x1234 as *mut u8);
    let r: CFRef<FakePtr> = unsafe { CFRef::from_create(fake) }.unwrap();
    assert_eq!(r.ptr(), fake);
    // Ownership escapes without a release — the caller took the +1 back.
    assert_eq!(r.into_raw(), fake);
}

#[test]
fn intern_and_cf_string_roundtrip_and_eq_interned() {
    let p1 = intern("AXWindowMoved");
    let p2 = intern("AXWindowMoved");
    assert_eq!(p1, p2);

    let fresh = cf_string_from_str("AXWindowMoved").unwrap();
    let other = cf_string_from_str("AXWindowCreated").unwrap();
    let unicode = cf_string_from_str("PengWM — workspace 🐧").unwrap();
    let empty = cf_string_from_str("").unwrap();
    unsafe {
        assert!(cf_string_eq_interned(fresh.ptr(), "AXWindowMoved"));
        assert!(!cf_string_eq_interned(other.ptr(), "AXWindowMoved"));
        assert!(!cf_string_eq_interned(std::ptr::null(), "AXWindowMoved"));
        assert_eq!(
            cf_string_to_string(fresh.ptr()).as_deref(),
            Some("AXWindowMoved")
        );
        assert_eq!(
            cf_string_to_string(unicode.ptr()).as_deref(),
            Some("PengWM — workspace 🐧")
        );
        assert_eq!(cf_string_to_string(empty.ptr()).as_deref(), Some(""));
        assert_eq!(cf_string_to_string(std::ptr::null()), None);
    }
}

#[test]
fn cf_string_as_utf8_and_owned_fallback_avoid_alloc_for_short_strings() {
    let short = cf_string_from_str("AXStandardWindow").unwrap();
    let unicode = cf_string_from_str("AXWindow—🐧").unwrap();
    let long_text = "x".repeat(200);
    let long = cf_string_from_str(&long_text).unwrap();

    unsafe {
        let mut stack = [0u8; 128];
        let mut owned = None;
        assert_eq!(
            cf_string_as_utf8_or_owned(short.ptr(), &mut stack, &mut owned),
            Some("AXStandardWindow")
        );
        assert!(owned.is_none(), "short string must not allocate");

        assert_eq!(
            cf_string_as_utf8_or_owned(unicode.ptr(), &mut stack, &mut owned),
            Some("AXWindow—🐧")
        );
        assert!(owned.is_none(), "short UTF-8 string must fit stack buffer");

        // Force fallback by supplying a small stack buffer when
        // `CFStringGetCStringPtr` returns null (non-ASCII / multi-byte).
        let long_unicode = cf_string_from_str(&"é".repeat(80)).unwrap();
        let mut tiny = [0u8; 16];
        let mut fallback_owned = None;
        assert_eq!(
            cf_string_as_utf8_or_owned(long_unicode.ptr(), &mut tiny, &mut fallback_owned)
                .map(str::len),
            Some(160)
        );

        // Long ASCII string also succeeds whether fast-ptr or owned fallback runs.
        let mut long_owned = None;
        assert_eq!(
            cf_string_as_utf8_or_owned(long.ptr(), &mut stack, &mut long_owned),
            Some(long_text.as_str())
        );

        let mut null_owned = None;
        assert_eq!(
            cf_string_as_utf8_or_owned(std::ptr::null(), &mut stack, &mut null_owned),
            None
        );
        assert!(null_owned.is_none());
    }
}

#[test]
fn borrowed_dict_readers_handle_values_missing_and_mismatches() {
    unsafe {
        let n77 = 77i64;
        let num77 = CFRef::from_create(CFNumberCreate(
            std::ptr::null(),
            kCFNumberSInt64Type,
            (&n77 as *const i64).cast(),
        ))
        .unwrap();
        let k_id64 = cf_string_from_str("id64").unwrap();
        let nested_keys = [k_id64.ptr() as *const c_void];
        let nested_vals = [num77.ptr() as *const c_void];
        let nested = CFRef::from_create(CFDictionaryCreate(
            std::ptr::null(),
            nested_keys.as_ptr(),
            nested_vals.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        ))
        .unwrap();

        let a1 = 1i64;
        let a2 = 2i64;
        let arr_num1 = CFRef::from_create(CFNumberCreate(
            std::ptr::null(),
            kCFNumberSInt64Type,
            (&a1 as *const i64).cast(),
        ))
        .unwrap();
        let arr_num2 = CFRef::from_create(CFNumberCreate(
            std::ptr::null(),
            kCFNumberSInt64Type,
            (&a2 as *const i64).cast(),
        ))
        .unwrap();
        let arr_elems = [
            arr_num1.ptr() as *const c_void,
            arr_num2.ptr() as *const c_void,
        ];
        let array = CFRef::from_create(CFArrayCreate(
            std::ptr::null(),
            arr_elems.as_ptr(),
            2,
            &kCFTypeArrayCallBacks,
        ))
        .unwrap();

        let n42 = 42i64;
        let num42 = CFRef::from_create(CFNumberCreate(
            std::ptr::null(),
            kCFNumberSInt64Type,
            (&n42 as *const i64).cast(),
        ))
        .unwrap();
        let f12 = 12.5f64;
        let frac12 = CFRef::from_create(CFNumberCreate(
            std::ptr::null(),
            kCFNumberFloat64Type,
            (&f12 as *const f64).cast(),
        ))
        .unwrap();
        let text_val = cf_string_from_str("hello").unwrap();

        let k_num = cf_string_from_str("num").unwrap();
        let k_frac = cf_string_from_str("frac").unwrap();
        let k_nested = cf_string_from_str("nested").unwrap();
        let k_arr = cf_string_from_str("arr").unwrap();
        let k_text = cf_string_from_str("text").unwrap();

        let keys = [
            k_num.ptr() as *const c_void,
            k_frac.ptr() as *const c_void,
            k_nested.ptr() as *const c_void,
            k_arr.ptr() as *const c_void,
            k_text.ptr() as *const c_void,
        ];
        let vals = [
            num42.ptr() as *const c_void,
            frac12.ptr() as *const c_void,
            nested.ptr() as *const c_void,
            array.ptr() as *const c_void,
            text_val.ptr() as *const c_void,
        ];
        let dict = CFRef::from_create(CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            keys.len() as core_foundation_sys::base::CFIndex,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        ))
        .unwrap();
        let raw = dict.ptr();

        assert_eq!(dict_get_i64(raw, "num"), Some(42));
        assert_eq!(dict_get_i64(raw, "missing"), None);
        assert_eq!(dict_get_i64(raw, "text"), None);
        assert_eq!(dict_get_i64(std::ptr::null(), "num"), None);

        assert_eq!(dict_get_f64(raw, "num"), Some(42.0));
        assert_eq!(dict_get_f64(raw, "frac"), Some(12.5));
        assert_eq!(dict_get_f64(raw, "missing"), None);
        assert_eq!(dict_get_f64(raw, "text"), None);
        assert_eq!(dict_get_f64(std::ptr::null(), "num"), None);

        let nested_ref = dict_get_dict(raw, "nested").expect("nested dict");
        assert_eq!(dict_get_i64(nested_ref, "id64"), Some(77));
        assert!(dict_get_dict(raw, "num").is_none());

        let arr_ref = dict_get_array(raw, "arr").expect("nested array");
        assert_eq!(CFArrayGetCount(arr_ref), 2);
        assert!(dict_get_array(raw, "text").is_none());

        let str_ref = dict_get_cf_string(raw, "text").expect("nested string");
        assert!(cf_string_eq_interned(str_ref, "hello"));
        assert!(dict_get_cf_string(raw, "num").is_none());
    }
}

#[test]
fn uuid_from_cf_string_parses_valid_and_rejects_null() {
    let valid = cf_string_from_str("6B29FC40-CA47-1067-B31D-00DD010662DA").unwrap();
    unsafe {
        let parsed = uuid_from_cf_string(valid.ptr()).expect("valid UUID");
        let formatted = CFRef::from_create(core_foundation_sys::uuid::CFUUIDCreateString(
            std::ptr::null(),
            parsed.ptr(),
        ))
        .expect("format UUID");
        assert!(cf_string_eq_interned(
            formatted.ptr(),
            "6B29FC40-CA47-1067-B31D-00DD010662DA"
        ));
        assert!(uuid_from_cf_string(std::ptr::null()).is_none());
    }
}

#[test]
fn run_loop_waker_wakes_pump_immediately() {
    let waker = std::sync::Arc::new(RunLoopWaker::for_current_thread().expect("waker"));

    // Pre-signaled before entering `run_loop_pump`: returns at once.
    waker.wake();
    let pre = std::time::Instant::now();
    run_loop_pump(1.0);
    assert!(
        pre.elapsed() < std::time::Duration::from_millis(200),
        "pre-signaled wake took {:?}",
        pre.elapsed()
    );

    // Signaled from a background thread while sleeping in `run_loop_pump`.
    let bg_waker = std::sync::Arc::clone(&waker);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(10));
        bg_waker.wake();
    });
    let bg = std::time::Instant::now();
    run_loop_pump(1.0);
    assert!(
        bg.elapsed() < std::time::Duration::from_millis(250),
        "cross-thread wake took {:?}",
        bg.elapsed()
    );
    handle.join().unwrap();
}
