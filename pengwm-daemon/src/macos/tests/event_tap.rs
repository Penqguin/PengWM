use super::*;
use crate::config::keybinds::KeybindConfig;
use crate::key_dispatch::PrefixConfig;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapIsEnabled(tap: CFMachPortRef) -> bool;
}

#[test]
fn dropdown_escape_state_swallows_press_repeats_and_matching_keyup() {
    let mut state = DropdownEscapeState::default();

    // Closed dropdown passes Escape through untouched.
    assert_eq!(
        state.on_event(kCGEventKeyDown, 0x35, 0, false, false),
        EscapeOutcome::Pass
    );
    assert_eq!(
        state.on_event(kCGEventKeyUp, 0x35, 0, false, false),
        EscapeOutcome::Pass
    );

    // Modified Escape passes through even while open.
    assert_eq!(
        state.on_event(kCGEventKeyDown, 0x35, 1 << 20, false, true),
        EscapeOutcome::Pass
    );

    // Initial bare Escape while open dismisses and swallows.
    assert_eq!(
        state.on_event(kCGEventKeyDown, 0x35, 0, false, true),
        EscapeOutcome::DismissAndSwallow
    );

    // Autorepeat Escape while closing/closed is swallowed without leaking.
    assert_eq!(
        state.on_event(kCGEventKeyDown, 0x35, 0, true, true),
        EscapeOutcome::SwallowOnly
    );
    assert_eq!(
        state.on_event(kCGEventKeyDown, 0x35, 0, true, false),
        EscapeOutcome::SwallowOnly
    );

    // Unrelated key-up passes through while Escape key-up is still pending.
    assert_eq!(
        state.on_event(kCGEventKeyUp, 0x04, 0, false, false),
        EscapeOutcome::Pass
    );

    // Matching Escape key-up is swallowed once, then state resets.
    assert_eq!(
        state.on_event(kCGEventKeyUp, 0x35, 0, false, false),
        EscapeOutcome::SwallowOnly
    );
    assert_eq!(
        state.on_event(kCGEventKeyUp, 0x35, 0, false, false),
        EscapeOutcome::Pass
    );
    assert_eq!(
        state.on_event(kCGEventKeyDown, 0x35, 0, false, false),
        EscapeOutcome::Pass
    );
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
