use super::*;
use std::collections::BTreeMap;

fn tmp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pengwm-persistence-unit-{}-{}",
        std::process::id(),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn empty_session() -> Session {
    Session::new(
        vec![Workspace::new("ws-1".into(), 1, (0, 0), (1920, 1080))],
        BTreeMap::from([(1, 0)]),
        vec![],
        10.0,
        5.0,
    )
}

fn placement(pid: i32, idx: usize, order: u64) -> PlacementInput {
    PlacementInput {
        pid,
        idx,
        bundle: Some("com.test".into()),
        title: Some(format!("win-{order}")),
        pending: None,
        order,
    }
}

#[test]
fn throttle_drains_after_interval_and_rearms_on_mutation() {
    let dir = tmp_dir("throttle");
    let path = dir.join("state.toml");
    let t0 = Instant::now();
    let mut p = SessionPersistence::new(path.clone(), t0);

    assert!(!p.should_drain(t0 + SESSION_SAVE_INTERVAL + Duration::from_secs(1)));

    p.note_placement(100, placement(42, 0, 1), t0, |_| true);
    assert!(!p.should_drain(t0 + SESSION_SAVE_INTERVAL - Duration::from_millis(1)));

    let t1 = t0 + SESSION_SAVE_INTERVAL;
    p.save_if_dirty(t1, |_| empty_session());
    assert!(path.exists(), "dirty session writes at interval");
    assert!(!p.should_drain(t1 + SESSION_SAVE_INTERVAL));

    p.note_placement(100, placement(42, 1, 1), t1, |_| true);
    assert!(!p.should_drain(t1 + SESSION_SAVE_INTERVAL - Duration::from_millis(1)));
    assert!(p.should_drain(t1 + SESSION_SAVE_INTERVAL));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_save_defers_retry_for_full_interval() {
    let dir = tmp_dir("retry-defer");
    // Pointing at an existing directory causes save_to rename/write to fail cleanly.
    let t0 = Instant::now();
    let mut p = SessionPersistence::new(dir.clone(), t0);
    p.mark_dirty();

    let t1 = t0 + SESSION_SAVE_INTERVAL;
    p.save_if_dirty(t1, |_| empty_session());
    assert!(
        !p.should_drain(t1 + Duration::from_secs(1)),
        "failed save must back off for a full interval"
    );
    assert!(p.should_drain(t1 + SESSION_SAVE_INTERVAL));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tombstone_cap_evicts_oldest_while_retaining_live_windows() {
    let mut t = Instant::now();
    let mut p = SessionPersistence::new(PathBuf::from("/tmp/unused"), t);

    // Windows 1..=3 stay tracked/live; windows 100..112 become tombstones.
    for live in 1..=3u64 {
        t += Duration::from_millis(1);
        p.note_placement(live, placement(42, 0, live), t, |_| true);
    }
    for wid in 100..112u64 {
        t += Duration::from_millis(1);
        p.note_placement(wid, placement(42, 1, wid), t, |id| id <= 3 || id == wid);
        p.note_closed(wid, 42, false, |id| id <= 3);
    }

    // All 3 live windows survive.
    for live in 1..=3u64 {
        assert!(p.rediscovery_hint(live, 42, 4).is_some());
    }
    // Only the newest SEATBELT_CAP_PER_PID (8) tombstones (104..112) survive.
    assert!(p.rediscovery_hint(103, 42, 4).is_none());
    assert!(p.rediscovery_hint(104, 42, 4).is_some());
    assert!(p.rediscovery_hint(111, 42, 4).is_some());
}

#[test]
fn confirmed_destroy_removes_seatbelt_entry_while_unconfirmed_admits_rediscovery() {
    let t0 = Instant::now();
    let mut p = SessionPersistence::new(PathBuf::from("/tmp/unused"), t0);
    p.note_placement(100, placement(42, 2, 7), t0, |_| true);
    p.note_placement(200, placement(42, 3, 8), t0, |_| true);

    p.note_closed(100, 42, false, |wid| wid != 100);
    assert_eq!(
        p.rediscovery_hint(100, 42, 4),
        Some(RediscoveryHint {
            workspace_idx: 2,
            pending: None,
            order: 7,
        })
    );

    p.note_closed(200, 42, true, |_| false);
    assert_eq!(p.rediscovery_hint(200, 42, 4), None);
    let ws = vec![
        Workspace::new("ws-1".into(), 1, (0, 0), (1920, 1080)),
        Workspace::new("ws-2".into(), 1, (0, 0), (1920, 1080)),
        Workspace::new("ws-3".into(), 1, (0, 0), (1920, 1080)),
        Workspace::new("ws-4".into(), 1, (0, 0), (1920, 1080)),
    ];
    let captured = p.capture_placements(&ws);
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].title.as_deref(), Some("win-7"));
}

#[test]
fn expire_pid_removes_only_matching_pid_records() {
    let dir = tmp_dir("expire_pid_dirty");
    let path = dir.join("state.toml");
    let t0 = Instant::now();
    let mut p = SessionPersistence::new(path.clone(), t0);
    p.note_placement(100, placement(42, 1, 1), t0, |_| true);
    p.note_placement(200, placement(99, 2, 2), t0, |_| true);
    p.save_to(
        &Session::new(Vec::new(), BTreeMap::new(), Vec::new(), 0.0, 0.0),
        &path,
        t0,
    )
    .unwrap();
    assert!(!p.should_drain(t0 + Duration::from_secs(10)));

    // Non-matching pid leaves dirty == false.
    p.expire_pid(777);
    assert!(!p.should_drain(t0 + Duration::from_secs(10)));

    // Matching pid removes only pid 42's record and marks dirty.
    p.expire_pid(42);
    assert!(p.rediscovery_hint(100, 42, 4).is_none());
    assert!(p.rediscovery_hint(200, 99, 4).is_some());
    assert!(p.should_drain(t0 + Duration::from_secs(10)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forget_removes_record_and_marks_dirty() {
    let dir = tmp_dir("forget");
    let path = dir.join("state.toml");
    let t0 = Instant::now();
    let mut p = SessionPersistence::new(path.clone(), t0);
    p.note_placement(100, placement(42, 1, 1), t0, |_| true);
    p.save_to(&empty_session(), &path, t0).unwrap();

    p.forget(100);
    assert!(p.rediscovery_hint(100, 42, 4).is_none());
    assert!(p.should_drain(t0 + SESSION_SAVE_INTERVAL));
    let _ = std::fs::remove_dir_all(&dir);
}
