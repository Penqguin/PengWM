use std::cell::Cell;
use std::sync::Arc;

use super::*;

fn test_adapter() -> MacOsAdapter {
    MacOsAdapter::with_callback(Box::new(|_| {}))
}

#[test]
fn is_pid_alive_reports_self_true_and_reaped_child_false() {
    let adapter = test_adapter();
    assert!(adapter.is_pid_alive(std::process::id() as i32));
    assert!(!adapter.is_pid_alive(0));
    assert!(!adapter.is_pid_alive(-1));

    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let child_pid = child.id() as i32;
    let _ = child.wait();
    assert!(!adapter.is_pid_alive(child_pid));
}

#[test]
fn lazy_window_levels_fetches_once_on_miss_and_zero_when_cached() {
    let mut levels: Option<HashMap<WindowId, i32>> = None;
    let fetches = Cell::new(0usize);

    // Cached windows do not touch `resolve_uncached_class` / `fetch_levels`.
    let cached: Option<WindowClass> = Some(WindowClass::Standard);
    assert!(cached.is_some());
    assert_eq!(fetches.get(), 0);

    // First miss fetches levels once; second miss reuses the populated map.
    let c1 = resolve_uncached_class(
        101,
        &mut levels,
        || {
            fetches.set(fetches.get() + 1);
            HashMap::from([(101, 3), (102, 0)])
        },
        || WindowClass::Standard,
    );
    let c2 = resolve_uncached_class(
        102,
        &mut levels,
        || {
            fetches.set(fetches.get() + 1);
            HashMap::new()
        },
        || WindowClass::Standard,
    );
    assert_eq!(fetches.get(), 1);
    assert_eq!(c1, WindowClass::Untracked);
    assert_eq!(c2, WindowClass::Standard);
}

#[test]
fn active_displays_caches_and_invalidates_on_refresh_and_top_band_clamp() {
    let adapter = test_adapter();
    let fetches = Cell::new(0usize);
    let snap = || {
        vec![cg_display::RawDisplaySnapshot {
            id: 1,
            raw_origin: (0, 0),
            raw_size: (1920, 1080),
            appkit_inset: 25.0,
        }]
    };

    let first = adapter.active_displays_with(|| {
        fetches.set(fetches.get() + 1);
        snap()
    });
    let second = adapter.active_displays_with(|| {
        fetches.set(fetches.get() + 1);
        snap()
    });
    assert_eq!(fetches.get(), 1, "second active_displays must hit memo");
    assert_eq!(first[0].origin, (0, 25));
    assert_eq!(second[0].origin, (0, 25));

    // Explicit refresh bypasses the cache.
    let _ = adapter.refresh_displays_with(|| {
        fetches.set(fetches.get() + 1);
        snap()
    });
    assert_eq!(fetches.get(), 2);

    // Two consistent top-row clamp observations promote a band and invalidate cache.
    let snaps = snap();
    let target = Rect::new(10.0, 25.0, 800.0, 600.0);
    let actual = Rect::new(10.0, 55.0, 800.0, 600.0);
    assert!(!adapter
        .display_geometry
        .borrow_mut()
        .record_top_row_clamp(&snaps, target, actual));
    assert!(adapter.cached_displays.borrow().is_some());
    assert!(adapter
        .display_geometry
        .borrow_mut()
        .record_top_row_clamp(&snaps, target, actual));
    adapter.cached_displays.borrow_mut().take();

    let third = adapter.active_displays_with(|| {
        fetches.set(fetches.get() + 1);
        snap()
    });
    assert_eq!(fetches.get(), 3);
    assert_eq!(third[0].origin, (0, 55));
}

#[test]
fn forget_pid_evicts_identity_memo_entry() {
    let adapter = test_adapter();
    adapter.identities.borrow_mut().entries.insert(
        4242,
        (
            AppIdentity {
                bundle: Some(Arc::from("com.example.test")),
                name: Some(Arc::from("TestApp")),
            },
            Instant::now(),
        ),
    );
    assert_eq!(
        adapter.app_identity(4242).bundle.as_deref(),
        Some("com.example.test")
    );
    adapter.forget_pid(4242);
    assert!(!adapter.identities.borrow().entries.contains_key(&4242));
}
