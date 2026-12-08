use super::*;

#[test]
fn skip_is_per_tag() {
    assert!(is_skipped("v0.7.0", &Some("v0.7.0".to_string())));
    assert!(!is_skipped("v0.7.1", &Some("v0.7.0".to_string())));
    assert!(!is_skipped("v0.7.0", &None));
}

#[test]
fn skip_file_roundtrip() {
    let _guard = crate::location::PENGWM_HOME_LOCK.lock().unwrap();
    // PENGWM_HOME is the test seam; serialized with location.rs via PENGWM_HOME_LOCK.
    let dir = std::env::temp_dir().join(format!("pengwm-skip-test-{}", std::process::id()));
    std::env::set_var("PENGWM_HOME", &dir);
    assert_eq!(read_skipped_tag(), None);
    write_skipped_tag("v0.7.0").unwrap();
    assert_eq!(read_skipped_tag(), Some("v0.7.0".to_string()));
    std::env::remove_var("PENGWM_HOME");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scheduler_gates_on_enabled_interval_and_in_flight() {
    let state: UpdateState = Arc::new(Mutex::new(None));
    let mut sched = UpdateScheduler::new(state);
    let t0 = Instant::now();

    // Disabled -> never due.
    assert!(!sched.is_due(false, t0));
    // Enabled with no prior run -> due immediately.
    assert!(sched.is_due(true, t0));

    // While in flight -> not due.
    sched.in_flight.store(true, Ordering::SeqCst);
    assert!(!sched.is_due(true, t0));
    sched.in_flight.store(false, Ordering::SeqCst);

    // Simulate check recorded at t0.
    sched.last_check = Some(t0);
    assert!(!sched.is_due(true, t0 + Duration::from_secs(60)));
    assert!(!sched.is_due(false, t0 + CHECK_INTERVAL));
    assert!(sched.is_due(true, t0 + CHECK_INTERVAL));
}
