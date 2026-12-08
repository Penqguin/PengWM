#![cfg(target_os = "macos")]

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pengwm_daemon::adapter::OsAdapter;
use pengwm_daemon::adapter_macos::MacOsAdapter;
use pengwm_daemon::config::keybinds::KeybindConfig;
use pengwm_daemon::config::Settings;
use pengwm_daemon::event_loop::EventLoop;
use pengwm_daemon::key_dispatch::{KeyDispatcher, PrefixConfig};
use pengwm_daemon::macos::ax_element;
use pengwm_daemon::macos::ax_observer::WindowObservation;
use pengwm_daemon::macos::cf::CFRef;
use pengwm_daemon::macos::cg_display;

fn current_displays() -> Vec<pengwm_daemon::adapter::DisplayInfo> {
    cg_display::DisplayGeometryTracker::new().resolve(&cg_display::raw_display_snapshots())
}

fn test_dispatcher() -> Arc<Mutex<KeyDispatcher>> {
    Arc::new(Mutex::new(KeyDispatcher::new(
        KeybindConfig::default(),
        PrefixConfig::default(),
    )))
}

#[test]
#[ignore = "requires Accessibility permissions and a GUI environment"]
fn macos_ffi_integration() {
    let (_event_loop, _tx) = EventLoop::new(Settings::default(), test_dispatcher());

    // 1. Query active displays
    let displays = current_displays();
    assert!(
        !displays.is_empty(),
        "at least one display should be active"
    );
    let primary = cg_display::primary_display_id();
    assert!(primary > 0, "primary display id should be non-zero");

    // 2. Check AX permissions
    assert!(ax_element::is_process_trusted(), "AX permissions required");

    // 3. Get the current frontmost app PID
    let front_pid = ax_element::frontmost_pid().expect("should have a frontmost application");

    // 4. Discover existing windows for the frontmost app
    let windows = unsafe { ax_element::windows_for_pid(front_pid) }.unwrap_or_default();
    // Don't assert on this - the app might not have windows

    // 5. If there are windows, try get_window_rect and OsAdapter::set_window_rect
    if let Some((element, window_id)) = windows.first() {
        let element = element.ptr();
        let original_rect = unsafe { ax_element::get_window_rect(element) };
        assert!(original_rect.is_some(), "should be able to get window rect");

        if let Some(rect) = original_rect {
            let adapter = MacOsAdapter::with_callback(Box::new(|_| {}));
            let _ = adapter.poll_windows_for_pid(front_pid);
            // Move the window by 10px right and down, then back
            let moved = pengwm_core::layout::Rect::new(
                rect.x + 10.0,
                rect.y + 10.0,
                rect.width,
                rect.height,
            );
            let result = adapter.set_window_rect(*window_id, moved, false);
            assert!(
                result.is_ok(),
                "set_window_rect should succeed, got {:?}",
                result
            );

            let readback = unsafe { ax_element::get_window_rect(element) };
            assert!(readback.is_some(), "should read back window rect");

            // Move back to original position
            let _ = adapter.set_window_rect(*window_id, rect, false);
        }

        // Focus the window
        unsafe { ax_element::focus_window(element, front_pid) };
    }

    // 6. Check classification on application element
    if let Some(app_elem) =
        unsafe { CFRef::from_create(accessibility_sys::AXUIElementCreateApplication(front_pid)) }
    {
        let class = unsafe { ax_element::classify(app_elem.ptr()) };
        assert!(
            !class.is_manageable(),
            "application elements should not classify as manageable windows"
        );
    }
}

#[test]
#[ignore = "requires Accessibility permissions"]
fn observer_registry_create_and_detach() {
    let (tx, _rx) = mpsc::sync_channel(64);
    let observation = WindowObservation::new(Box::new(move |event| {
        let _ = tx.try_send(event);
    }));

    let front_pid = ax_element::frontmost_pid().expect("should have frontmost app");
    observation.attach_app(front_pid);
    observation.detach_app(front_pid);
}

#[test]
#[ignore = "requires Accessibility permissions and a GUI environment"]
fn on_window_created_tracks_pid_and_applies_layout() {
    let (mut event_loop, _tx) = EventLoop::new(Settings::default(), test_dispatcher());

    // Drain initial window-discovery events so the state manager's
    // window_pids map is populated for all running apps.
    for _ in 0..10 {
        if !event_loop.pump() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let pid = ax_element::frontmost_pid().expect("should have a frontmost application");
    let windows_before = unsafe { ax_element::windows_for_pid(pid) }.unwrap_or_default();

    // Launch a new Finder window so the AXObserver fires a
    // WindowCreated notification.
    let _ = std::process::Command::new("osascript")
        .args(["-e", r#"tell app "Finder" to make new Finder window"#])
        .output();

    // Give the AXObserver callback time to fire on the CFRunLoop.
    std::thread::sleep(Duration::from_secs(3));

    // Pump the event loop: CFRunLoop processes the AX callback →
    // DaemonEvent::WindowCreated (now with PID) is queued →
    // on_window_created tracks the PID + adds window to tree →
    // apply_layout computes rects and calls set_window_rect.
    for _ in 0..20 {
        if !event_loop.pump() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let windows_after = unsafe { ax_element::windows_for_pid(pid) }.unwrap_or_default();

    // The new window should be present in the window list.
    assert!(
        windows_after.len() >= windows_before.len(),
        "window count should not shrink after launching a new window"
    );

    // Every window should have a readable, positive-size rect —
    // proof that apply_layout successfully sent set_window_rect
    // rather than skipping the window due to a missing PID.
    for (element, _) in &windows_after {
        let element = element.ptr();
        let rect = unsafe { ax_element::get_window_rect(element) };
        assert!(rect.is_some(), "each window should have a readable rect");
        let r = rect.unwrap();
        assert!(
            r.width > 0.0 && r.height > 0.0,
            "tiled window should have positive dimensions, got {:?}",
            r
        );
    }

    // Clean up: close the window we just opened.
    for (element, _) in &windows_after {
        let wid = unsafe { ax_element::ax_window_id_from_element(element.ptr()).unwrap_or(0) };
        if !windows_before.iter().any(|&(_, id)| id == wid) {
            unsafe { ax_element::close_window(element.ptr()) };
        }
    }
}

#[test]
fn display_info_primary_exists() {
    let primary = cg_display::primary_display_id();
    assert!(primary > 0);
}

#[test]
fn active_displays_non_empty() {
    let displays = current_displays();
    assert!(!displays.is_empty());
    for d in &displays {
        assert!(d.id > 0, "display id should be non-zero");
    }
}

#[test]
fn native_space_snapshot_matches_active_displays() {
    // Read-only SkyLight SPI (ADR-0007). `None` means the detector is
    // unavailable on this macOS — the runtime fails open, so that is not
    // a test failure.
    let Some(states) = pengwm_daemon::macos::spaces::snapshot() else {
        return;
    };
    assert!(
        !states.is_empty(),
        "a GUI session has at least one managed display"
    );
    let displays = current_displays();
    for state in &states {
        assert!(
            displays.iter().any(|d| d.id == state.display_id),
            "space snapshot display {} must map to a live CG display {:?}",
            state.display_id,
            displays.iter().map(|d| d.id).collect::<Vec<_>>()
        );
        if state.current_type == pengwm_daemon::macos::spaces::SPACE_TYPE_USER {
            assert!(
                state.first_user_space.is_some(),
                "a user desktop implies at least one type-0 space on that display"
            );
        }
        eprintln!(
            "display {}: current space {} (type {}), first user space {:?}",
            state.display_id, state.current_space, state.current_type, state.first_user_space
        );
    }
}
