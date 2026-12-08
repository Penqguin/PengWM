use super::*;

fn test_path(tag: &str) -> String {
    let path = std::env::temp_dir().join(format!("pengwm-guard-{tag}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path.to_str().unwrap().to_owned()
}

#[test]
fn health_is_intact_right_after_capture() {
    let path = test_path("intact");
    let listener = bind_first(&path, "test").unwrap();
    let mut guard = SocketGuard::capture(&path);
    assert_eq!(guard.health(), SocketHealth::Intact);
    // A tick on an intact socket is a no-op.
    assert!(guard.tick(Instant::now()).is_none());
    drop(listener);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn health_detects_missing_and_heals_with_a_fresh_listener() {
    let path = test_path("missing");
    let listener = bind_first(&path, "test").unwrap();
    let mut guard = SocketGuard::capture(&path);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(guard.health(), SocketHealth::Missing);

    let fresh = guard.tick(Instant::now()).expect("rebind after rm");
    assert_eq!(guard.health(), SocketHealth::Intact);
    // The fresh listener is live on the path; the old one is now redundant.
    assert!(UnixStream::connect(&path).is_ok());
    drop(listener);
    drop(fresh);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn health_detects_foreign_and_reclaims() {
    let path = test_path("foreign");
    let listener = bind_first(&path, "test").unwrap();
    let mut guard = SocketGuard::capture(&path);
    // A rival steals the path the old way: unlink, then bind.
    std::fs::remove_file(&path).unwrap();
    let rival = UnixListener::bind(&path).unwrap();
    assert_eq!(guard.health(), SocketHealth::Foreign);

    let fresh = guard.tick(Instant::now()).expect("reclaim foreign socket");
    assert_eq!(guard.health(), SocketHealth::Intact);
    drop(listener);
    drop(rival);
    drop(fresh);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn bind_first_refuses_to_steal_a_live_socket() {
    let path = test_path("nosteal");
    let winner = bind_first(&path, "test").unwrap();
    // Live peer → hard stop, and the winner's file survives.
    assert!(bind_first(&path, "test").is_err());
    assert!(Path::new(&path).exists());
    drop(winner);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn bind_first_rebinds_a_stale_file() {
    let path = test_path("stale");
    // Dead socket file: bound, then the listener is dropped. The file
    // stays on disk but refuses connections.
    drop(UnixListener::bind(&path).unwrap());
    let listener = bind_first(&path, "test").expect("stale file must be rebound");
    assert!(UnixStream::connect(&path).is_ok());
    drop(listener);
    let _ = std::fs::remove_file(&path);
}
