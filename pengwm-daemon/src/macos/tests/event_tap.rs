use super::*;
use crate::config::keybinds::KeybindConfig;
use crate::key_dispatch::PrefixConfig;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapIsEnabled(tap: CFMachPortRef) -> bool;
}

#[test]
#[ignore = "requires Accessibility permission and a GUI session"]
fn native_tap_recovers_and_releases_callback_context() {
    assert!(crate::macos::ax_element::is_process_trusted());
    let (tx, rx) = mpsc::sync_channel(1);
    let tap = start(
        tx,
        Arc::new(Mutex::new(KeyDispatcher::new(
            KeybindConfig::default(),
            PrefixConfig::default(),
        ))),
    )
    .expect("create native event tap");
    let port = tap.0.tap.clone();
    unsafe {
        CGEventTapEnable(port.ptr(), false);
        assert!(!CGEventTapIsEnabled(port.ptr()));
        // No proxy or event is available on this synthetic notification.
        event_tap_callback(
            std::ptr::null_mut(),
            kCGEventTapDisabledByTimeout,
            std::ptr::null_mut(),
            tap.0.ctx.cast(),
        );
        assert!(CGEventTapIsEnabled(port.ptr()));
    }
    drop(tap);
    assert_eq!(
        unsafe { core_foundation_sys::mach_port::CFMachPortIsValid(port.ptr()) },
        0
    );
    assert!(
        matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)),
        "the tap context's sender was dropped"
    );
}
