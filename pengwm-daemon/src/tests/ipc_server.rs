use super::*;

fn temp_sock(tag: &str) -> String {
    let p = std::env::temp_dir().join(format!("pengwm-ipc-unit-{tag}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p.to_str().unwrap().to_owned()
}

#[test]
fn oversize_payload_returns_error_and_closes() {
    let path = temp_sock("oversize");
    let (tx, rx) = mpsc::sync_channel(16);
    let mut server = IpcServer::bind(tx, &path).unwrap();

    let client_path = path.clone();
    let client_handle = std::thread::spawn(move || {
        let mut client = UnixStream::connect(&client_path).unwrap();
        let big = vec![b'a'; MAX_REQUEST_BYTES + 1];
        let _ = client.write_all(&big);
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut resp = String::new();
        client.read_to_string(&mut resp).unwrap();
        resp
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        server.accept_pending(Instant::now());
        let ids: Vec<u64> = server.inner.borrow().clients.iter().map(|c| c.id).collect();
        for id in ids {
            server.drive_read(id, Instant::now());
        }
        if client_handle.is_finished() && server.client_count() == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "oversize test timed out");
        std::thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(server.client_count(), 0);
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

    let resp = client_handle.join().unwrap();
    let parsed: DaemonResponse = serde_json::from_str(&resp).expect("valid error JSON");
    assert!(
        matches!(parsed, DaemonResponse::Error { ref message } if message == OVERSIZE_ERROR_MSG),
        "unexpected response: {parsed:?}"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn idle_client_evicted_after_read_timeout() {
    let path = temp_sock("timeout");
    let (tx, _rx) = mpsc::sync_channel(16);
    let mut server = IpcServer::bind(tx, &path).unwrap();

    let t0 = Instant::now();
    let mut client = UnixStream::connect(&path).unwrap();
    // Send partial bytes without EOF so client remains in `Reading`.
    client.write_all(b"{\"Focus\":").unwrap();
    server.accept_pending(t0);
    assert_eq!(server.client_count(), 1);

    // Before 5 s: client stays alive.
    server.tick(t0 + Duration::from_secs(4));
    assert_eq!(server.client_count(), 1);

    // At 5 s: client is evicted and closed.
    server.tick(t0 + READ_TIMEOUT);
    assert_eq!(server.client_count(), 0);

    let mut buf = Vec::new();
    assert_eq!(client.read_to_end(&mut buf).unwrap(), 0);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn enforces_max_32_client_cap() {
    let path = temp_sock("cap32");
    let (tx, _rx) = mpsc::sync_channel(16);
    let mut server = IpcServer::bind(tx, &path).unwrap();
    let t0 = Instant::now();

    let mut kept = Vec::new();
    for _ in 0..MAX_CLIENTS {
        kept.push(UnixStream::connect(&path).unwrap());
    }
    server.accept_pending(t0);
    assert_eq!(server.client_count(), MAX_CLIENTS);

    // 33rd client is dropped immediately.
    let mut extra = UnixStream::connect(&path).unwrap();
    server.accept_pending(t0);
    assert_eq!(server.client_count(), MAX_CLIENTS);
    let mut buf = Vec::new();
    assert_eq!(extra.read_to_end(&mut buf).unwrap(), 0);

    drop(kept);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn partial_write_client_roundtrip_succeeds() {
    let path = temp_sock("partial");
    let (tx, rx) = mpsc::sync_channel(16);
    let mut server = IpcServer::bind(tx, &path).unwrap();
    let t0 = Instant::now();

    let json = serde_json::to_string(&Command::QueryState).unwrap();
    let mid = json.len() / 2;

    let mut client = UnixStream::connect(&path).unwrap();
    client.write_all(&json.as_bytes()[..mid]).unwrap();
    server.accept_pending(t0);
    assert_eq!(server.client_count(), 1);
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

    client.write_all(&json.as_bytes()[mid..]).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    let cid = server.inner.borrow().clients[0].id;
    server.drive_read(cid, t0 + Duration::from_millis(10));

    match rx.try_recv().unwrap() {
        DaemonEvent::Command(Command::QueryState, Some(rtx)) => {
            rtx.try_send(DaemonResponse::Ack).unwrap();
        }
        other => panic!("unexpected event: {other:?}"),
    }

    server.tick(t0 + Duration::from_millis(20));
    assert_eq!(server.client_count(), 0);

    let mut resp = String::new();
    client.read_to_string(&mut resp).unwrap();
    assert_eq!(resp, "\"Ack\"");
    let _ = std::fs::remove_file(&path);
}

#[cfg(target_os = "macos")]
#[test]
fn cf_run_loop_ipc_roundtrips_with_zero_threads() {
    let path = temp_sock("cfrunloop");
    let (tx, rx) = mpsc::sync_channel(16);
    let mut server = IpcServer::bind_cf(tx, &path).unwrap();

    let client_path = path.clone();
    let handle = std::thread::spawn(move || {
        let mut stream = UnixStream::connect(&client_path).unwrap();
        let body = serde_json::to_string(&Command::QueryState).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        resp
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    let reply_tx = loop {
        crate::macos::cf::run_loop_pump(0.05);
        if let Ok(DaemonEvent::Command(Command::QueryState, Some(rtx))) = rx.try_recv() {
            break rtx;
        }
        assert!(
            Instant::now() < deadline,
            "CFRunLoop did not accept/read IPC command"
        );
    };
    reply_tx.try_send(DaemonResponse::Ack).unwrap();
    server.tick(Instant::now());

    let resp = handle.join().unwrap();
    assert_eq!(resp, "\"Ack\"");
    drop(server);
    let _ = std::fs::remove_file(&path);
}
