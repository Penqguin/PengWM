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
fn resolve_uncached_class_skips_fetch_levels_for_unmanageable_classes() {
    let mut levels: Option<HashMap<WindowId, i32>> = None;
    let fetches = Cell::new(0usize);

    let sheet = resolve_uncached_class(
        201,
        &mut levels,
        || {
            fetches.set(fetches.get() + 1);
            HashMap::from([(201, 0)])
        },
        || WindowClass::Sheet,
    );
    let unknown = resolve_uncached_class(
        202,
        &mut levels,
        || {
            fetches.set(fetches.get() + 1);
            HashMap::from([(202, 0)])
        },
        || WindowClass::Unknown,
    );
    assert_eq!(sheet, WindowClass::Sheet);
    assert_eq!(unknown, WindowClass::Unknown);
    assert_eq!(
        fetches.get(),
        0,
        "unmanageable classes must never trigger CGWindowListCopyWindowInfo"
    );
    assert!(levels.is_none());

    let dialog = resolve_uncached_class(
        203,
        &mut levels,
        || {
            fetches.set(fetches.get() + 1);
            HashMap::from([(203, 0)])
        },
        || WindowClass::Dialog,
    );
    assert_eq!(dialog, WindowClass::Dialog);
    assert_eq!(fetches.get(), 1, "manageable class must query levels");
}

#[test]
fn active_displays_caches_and_invalidates_on_refresh_and_top_band_clamp() {
    let adapter = test_adapter();
    let cg_fetches = Cell::new(0usize);
    let inset_fetches = Cell::new(0usize);
    let t0 = Instant::now();
    let cg = || {
        cg_fetches.set(cg_fetches.get() + 1);
        vec![cg_display::CgDisplaySnapshot {
            id: 1,
            raw_origin: (0, 0),
            raw_size: (1920, 1080),
        }]
    };
    let insets = || {
        inset_fetches.set(inset_fetches.get() + 1);
        vec![(1, 25.0)]
    };

    let first = adapter.active_displays_with(cg, insets, t0);
    let second = adapter.active_displays_with(cg, insets, t0 + Duration::from_secs(1));
    assert_eq!(cg_fetches.get(), 1, "second active_displays must hit memo");
    assert_eq!(inset_fetches.get(), 1);
    assert_eq!(first[0].origin, (0, 25));
    assert_eq!(second[0].origin, (0, 25));

    // Explicit refresh bypasses the cache.
    let _ = adapter.refresh_displays_with(cg, insets, t0 + Duration::from_secs(2));
    assert_eq!(cg_fetches.get(), 2);
    assert_eq!(inset_fetches.get(), 2);

    // Two consistent top-row clamp observations promote a band and invalidate cache.
    let snaps = vec![cg_display::RawDisplaySnapshot {
        id: 1,
        raw_origin: (0, 0),
        raw_size: (1920, 1080),
        appkit_inset: 25.0,
    }];
    let target = Rect::new(10.0, 25.0, 800.0, 600.0);
    let actual = Rect::new(10.0, 55.0, 800.0, 600.0);
    assert!(!adapter
        .display_geometry
        .borrow_mut()
        .record_top_row_clamp(&snaps, target, actual));
    assert!(adapter.display_cache.borrow().resolved.is_some());
    assert!(adapter
        .display_geometry
        .borrow_mut()
        .record_top_row_clamp(&snaps, target, actual));
    adapter.display_cache.borrow_mut().resolved = None;

    let third = adapter.active_displays_with(cg, insets, t0 + Duration::from_secs(3));
    assert_eq!(cg_fetches.get(), 3);
    assert_eq!(inset_fetches.get(), 3);
    assert_eq!(third[0].origin, (0, 55));
}

#[test]
fn sync_displays_skips_nsscreen_when_cg_unchanged_within_30s_and_refreshes_on_change_or_expiry() {
    let adapter = test_adapter();
    let cg_fetches = Cell::new(0usize);
    let inset_fetches = Cell::new(0usize);
    let t0 = Instant::now();
    let current_cg = RefCell::new(vec![cg_display::CgDisplaySnapshot {
        id: 1,
        raw_origin: (0, 0),
        raw_size: (1920, 1080),
    }]);
    let current_inset = Cell::new(25.0f64);

    let fetch_cg = || {
        cg_fetches.set(cg_fetches.get() + 1);
        current_cg.borrow().clone()
    };
    let fetch_insets = || {
        inset_fetches.set(inset_fetches.get() + 1);
        vec![(1, current_inset.get()), (2, 0.0)]
    };

    // Initial sync populates cache and reads NSScreen insets once.
    let initial = adapter.sync_displays_with(fetch_cg, fetch_insets, t0);
    assert_eq!(initial[0].origin, (0, 25));
    assert_eq!(cg_fetches.get(), 1);
    assert_eq!(inset_fetches.get(), 1);

    // Within 30 s with unchanged CG snapshot: queries CG gate, skips NSScreen.
    let cached = adapter.sync_displays_with(fetch_cg, fetch_insets, t0 + Duration::from_secs(10));
    assert_eq!(cached[0].origin, (0, 25));
    assert_eq!(cg_fetches.get(), 2);
    assert_eq!(
        inset_fetches.get(),
        1,
        "NSScreen must be skipped within 30 s"
    );

    // Forced refresh reads NSScreen immediately (e.g. menu-bar auto-hide toggle).
    current_inset.set(0.0);
    let forced =
        adapter.refresh_displays_with(fetch_cg, fetch_insets, t0 + Duration::from_secs(12));
    assert_eq!(forced[0].origin, (0, 0));
    assert_eq!(inset_fetches.get(), 2);

    // After 30 s fallback interval elapses, sync_displays refreshes NSScreen even if CG matches.
    current_inset.set(32.0);
    let after_29s =
        adapter.sync_displays_with(fetch_cg, fetch_insets, t0 + Duration::from_secs(41));
    assert_eq!(after_29s[0].origin, (0, 0));
    assert_eq!(inset_fetches.get(), 2);

    let after_30s =
        adapter.sync_displays_with(fetch_cg, fetch_insets, t0 + Duration::from_secs(42));
    assert_eq!(after_30s[0].origin, (0, 32));
    assert_eq!(inset_fetches.get(), 3);

    // Bounds change triggers immediate NSScreen refresh even within 30 s.
    *current_cg.borrow_mut() = vec![cg_display::CgDisplaySnapshot {
        id: 1,
        raw_origin: (0, 0),
        raw_size: (2560, 1440),
    }];
    let resized = adapter.sync_displays_with(fetch_cg, fetch_insets, t0 + Duration::from_secs(44));
    assert_eq!(resized[0].size, (2560, 1408));
    assert_eq!(inset_fetches.get(), 4);

    // Display ID change triggers immediate NSScreen refresh even within 30 s.
    *current_cg.borrow_mut() = vec![
        cg_display::CgDisplaySnapshot {
            id: 1,
            raw_origin: (0, 0),
            raw_size: (2560, 1440),
        },
        cg_display::CgDisplaySnapshot {
            id: 2,
            raw_origin: (2560, 0),
            raw_size: (1920, 1080),
        },
    ];
    let replugged =
        adapter.sync_displays_with(fetch_cg, fetch_insets, t0 + Duration::from_secs(46));
    assert_eq!(replugged.len(), 2);
    assert_eq!(inset_fetches.get(), 5);
}

#[test]
fn forget_pid_evicts_identity_and_app_element_entries() {
    let adapter = test_adapter();
    let self_pid = std::process::id() as i32;
    let app_elem = unsafe { ax_element::create_app_element(self_pid) };
    adapter.pid_resources.borrow_mut().insert(
        4242,
        PidResources {
            app_element: app_elem,
            identity: Some(CachedIdentity {
                identity: AppIdentity {
                    bundle: Some(Arc::from("com.example.test")),
                    name: Some(Arc::from("TestApp")),
                },
                cached_at: Instant::now(),
            }),
        },
    );
    assert_eq!(
        adapter.app_identity(4242).bundle.as_deref(),
        Some("com.example.test")
    );
    assert!(adapter.cached_pids().contains(&4242));
    adapter.forget_pid(4242);
    assert!(!adapter.pid_resources.borrow().contains_key(&4242));
    assert!(!adapter.cached_pids().contains(&4242));
}

#[test]
fn negative_identities_use_10s_ttl_and_prune_on_small_miss_resolution() {
    let adapter = test_adapter();
    let t0 = Instant::now();
    let small_fetches = Cell::new(0usize);

    // First lookup for pid 1001 resolves negatively (both bundle and name None).
    let res = adapter.resolved_identities_with(
        &[1001],
        t0,
        |missing| {
            small_fetches.set(small_fetches.get() + 1);
            assert_eq!(missing, &[1001]);
            vec![(1001, AppIdentity::default())]
        },
        || panic!("<= 4 misses must not call running_app_identities"),
    );
    assert_eq!(small_fetches.get(), 1);
    assert_eq!(res.get(&1001), Some(&AppIdentity::default()));

    // Within 10 s: negative entry hits cache (0 new fetches).
    let _ = adapter.resolved_identities_with(
        &[1001],
        t0 + Duration::from_secs(9),
        |_| panic!("negative identity within 10 s TTL must hit cache"),
        || panic!("should not scan all"),
    );
    assert_eq!(small_fetches.get(), 1);

    // Also seed a positive identity (pid 1002) and an app-element + expired negative
    // identity (pid 1003) at t0.
    let _ = adapter.resolved_identities_with(
        &[1002],
        t0,
        |_| {
            vec![(
                1002,
                AppIdentity {
                    bundle: Some(Arc::from("com.example.pos")),
                    name: Some(Arc::from("Pos")),
                },
            )]
        },
        || panic!("should not scan all"),
    );
    let self_pid = std::process::id() as i32;
    let app_elem = unsafe { ax_element::create_app_element(self_pid) };
    assert!(app_elem.is_some());
    adapter.pid_resources.borrow_mut().insert(
        1003,
        PidResources {
            app_element: app_elem,
            identity: Some(CachedIdentity {
                identity: AppIdentity::default(),
                cached_at: t0,
            }),
        },
    );

    // At t0 + 10 s, resolving an unrelated <= 4 miss (pid 1004) prunes expired
    // negative entries: 1001 is dropped entirely, 1003 loses its identity while
    // keeping its app_element, and positive 1002 (60 s TTL) remains cached.
    let _ = adapter.resolved_identities_with(
        &[1004],
        t0 + Duration::from_secs(10),
        |missing| {
            small_fetches.set(small_fetches.get() + 1);
            assert_eq!(missing, &[1004]);
            vec![(
                1004,
                AppIdentity {
                    bundle: Some(Arc::from("com.example.other")),
                    name: None,
                },
            )]
        },
        || panic!("<= 4 misses must not call running_app_identities"),
    );
    assert_eq!(small_fetches.get(), 2);

    let resources = adapter.pid_resources.borrow();
    assert!(
        !resources.contains_key(&1001),
        "expired negative identity-only entry must be pruned on small miss resolution"
    );
    assert!(
        resources.contains_key(&1002),
        "positive identity within 60 s TTL must survive"
    );
    let entry_1003 = resources
        .get(&1003)
        .expect("entry with app_element must survive identity pruning");
    assert!(entry_1003.app_element.is_some());
    assert!(
        entry_1003.identity.is_none(),
        "expired negative identity must be cleared even when app_element keeps the entry"
    );
    drop(resources);

    // Positive identity stays cached up to 59 s and expires at 60 s.
    let _ = adapter.resolved_identities_with(
        &[1002],
        t0 + Duration::from_secs(59),
        |_| panic!("positive identity within 60 s TTL must hit cache"),
        || panic!("should not scan all"),
    );
    // At t0 + 60 s, an unrelated <= 4 miss prunes unqueried expired positive
    // entries too (1002 is dropped, while 1004 cached at t0 + 10 s survives).
    let _ = adapter.resolved_identities_with(
        &[1005],
        t0 + Duration::from_secs(60),
        |missing| {
            small_fetches.set(small_fetches.get() + 1);
            assert_eq!(missing, &[1005]);
            vec![(
                1005,
                AppIdentity {
                    bundle: Some(Arc::from("com.example.fresh")),
                    name: None,
                },
            )]
        },
        || panic!("should not scan all"),
    );
    assert_eq!(small_fetches.get(), 3);
    let resources = adapter.pid_resources.borrow();
    assert!(
        !resources.contains_key(&1002),
        "expired positive identity must be pruned on small miss resolution"
    );
    assert!(
        resources.contains_key(&1004),
        "positive identity still within 60 s TTL must survive"
    );
}

#[test]
fn large_miss_batch_caches_negative_identities_and_gcs_vanished_positives() {
    let adapter = test_adapter();
    let t0 = Instant::now();
    let self_pid = std::process::id() as i32;
    let app_elem = unsafe { ax_element::create_app_element(self_pid) };

    adapter.pid_resources.borrow_mut().insert(
        2001,
        PidResources {
            app_element: None,
            identity: Some(CachedIdentity {
                identity: AppIdentity {
                    bundle: Some(Arc::from("com.example.gone")),
                    name: None,
                },
                cached_at: t0,
            }),
        },
    );
    adapter.pid_resources.borrow_mut().insert(
        2002,
        PidResources {
            app_element: app_elem,
            identity: Some(CachedIdentity {
                identity: AppIdentity {
                    bundle: Some(Arc::from("com.example.gone2")),
                    name: None,
                },
                cached_at: t0,
            }),
        },
    );

    // Batch of 5 misses where pid 5 is unresolved (absent from live).
    let batch = [1, 2, 3, 4, 5];
    let res = adapter.resolved_identities_with(
        &batch,
        t0 + Duration::from_secs(1),
        |_| panic!("> 4 misses must use running_app_identities"),
        || {
            [1, 2, 3, 4]
                .iter()
                .map(|&pid| {
                    (
                        pid,
                        AppIdentity {
                            bundle: Some(Arc::from("com.example.live")),
                            name: Some(Arc::from("Live")),
                        },
                    )
                })
                .collect()
        },
    );
    assert_eq!(
        res.get(&5),
        Some(&AppIdentity::default()),
        "unresolved pid in > 4 batch must be returned in the result map"
    );

    // Within 10 s: unresolved pid 5 must hit the negative cache (0 new fetches).
    let hit = adapter.resolved_identities_with(
        &[5],
        t0 + Duration::from_secs(9),
        |_| panic!("unresolved pid from > 4 batch must stay negatively cached for 10 s"),
        || panic!("should not scan all"),
    );
    assert_eq!(hit.get(&5), Some(&AppIdentity::default()));

    let resources = adapter.pid_resources.borrow();
    assert!(!resources.contains_key(&2001));
    let entry_2002 = resources
        .get(&2002)
        .expect("app_element entry survives vanished identity GC");
    assert!(entry_2002.app_element.is_some());
    assert!(entry_2002.identity.is_none());
    drop(resources);

    // At t0 + 11 s (10 s after caching at t0 + 1 s), an unrelated miss prunes pid 5.
    let _ = adapter.resolved_identities_with(
        &[6],
        t0 + Duration::from_secs(11),
        |_| {
            vec![(
                6,
                AppIdentity {
                    bundle: Some(Arc::from("com.example.six")),
                    name: None,
                },
            )]
        },
        || panic!("should not scan all"),
    );
    assert!(
        !adapter.pid_resources.borrow().contains_key(&5),
        "negative identity from > 4 batch must expire and prune after 10 s"
    );
}

#[test]
fn cached_pids_includes_identity_and_app_element_only_pids_unlike_observed_pids() {
    let adapter = test_adapter();
    let self_pid = std::process::id() as i32;
    let app_elem = unsafe { ax_element::create_app_element(self_pid) };

    adapter.pid_resources.borrow_mut().insert(
        3001,
        PidResources {
            app_element: None,
            identity: Some(CachedIdentity {
                identity: AppIdentity {
                    bundle: Some(Arc::from("com.example.idonly")),
                    name: None,
                },
                cached_at: Instant::now(),
            }),
        },
    );
    adapter.pid_resources.borrow_mut().insert(
        3002,
        PidResources {
            app_element: app_elem,
            identity: None,
        },
    );

    assert!(
        adapter.observed_pids().is_empty(),
        "identity-only and app-element-only pids must never appear in observed_pids"
    );
    assert_eq!(adapter.cached_pids(), vec![3001, 3002]);
}

#[test]
fn attach_and_refresh_aged_observers_invalidate_cached_app_elements() {
    let mut adapter = test_adapter();
    let self_pid = std::process::id() as i32;
    let elem_1 = unsafe { ax_element::create_app_element(self_pid) };
    let elem_2 = unsafe { ax_element::create_app_element(self_pid) };

    adapter.pid_resources.borrow_mut().insert(
        4001,
        PidResources {
            app_element: elem_1,
            identity: Some(CachedIdentity {
                identity: AppIdentity {
                    bundle: Some(Arc::from("com.example.kept")),
                    name: Some(Arc::from("Kept")),
                },
                cached_at: Instant::now(),
            }),
        },
    );
    adapter.pid_resources.borrow_mut().insert(
        4002,
        PidResources {
            app_element: elem_2,
            identity: None,
        },
    );

    // attach_observer clears cached app_element (keeping identity, dropping empty entry).
    adapter.attach_observer(4001);
    adapter.attach_observer(4002);
    {
        let resources = adapter.pid_resources.borrow();
        let r4001 = resources.get(&4001).expect("identity keeps 4001 entry");
        assert!(r4001.app_element.is_none());
        assert!(r4001.identity.is_some());
        assert!(
            !resources.contains_key(&4002),
            "entry with no identity is removed when app_element is invalidated"
        );
    }

    // Re-populate app_elements and verify aged refresh invalidates only refreshed pids.
    let elem_3 = unsafe { ax_element::create_app_element(self_pid) };
    let elem_4 = unsafe { ax_element::create_app_element(self_pid) };
    adapter.pid_resources.borrow_mut().insert(
        4001,
        PidResources {
            app_element: elem_3,
            identity: None,
        },
    );
    adapter.pid_resources.borrow_mut().insert(
        4003,
        PidResources {
            app_element: elem_4,
            identity: None,
        },
    );

    adapter.refresh_aged_observers_with(|| vec![4001]);
    let resources = adapter.pid_resources.borrow();
    assert!(!resources.contains_key(&4001));
    assert!(
        resources
            .get(&4003)
            .and_then(|r| r.app_element.as_ref())
            .is_some(),
        "non-refreshed pid keeps its cached app_element"
    );
}
