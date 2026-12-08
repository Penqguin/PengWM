use super::*;
use std::os::unix::net::UnixListener;

#[test]
fn send_command_roundtrips_over_socket() {
    let path = std::env::temp_dir().join(format!("pengwm-ipc-test-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let path_str = path.to_str().unwrap().to_string();
    let listener = UnixListener::bind(&path).unwrap();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = vec![0u8; 4096];
        let n = stream.read(&mut buf).unwrap();
        let cmd: Command = serde_json::from_slice(&buf[..n]).unwrap();
        assert!(matches!(cmd, Command::Workspace { id: 3 }));
        stream.write_all(br#"{"Ack":{}}"#).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
    });

    let resp = send_command_at(&Command::Workspace { id: 3 }, &path_str).unwrap();
    assert!(resp.contains("Ack"));
    server.join().unwrap();
    let _ = std::fs::remove_file(&path);
}

#[test]
fn send_command_times_out_against_a_wedged_daemon() {
    let path = std::env::temp_dir().join(format!("pengwm-ipc-wedge-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let path_str = path.to_str().unwrap().to_string();
    let listener = UnixListener::bind(&path).unwrap();

    // Accept and never answer: a stalled daemon. The client must fail
    // bounded (read timeout), never hang — the menubar's Quit runs on
    // its main thread through this function.
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        std::mem::forget(stream); // hold the connection open, never write
    });

    let started = std::time::Instant::now();
    let result = send_command_at(&Command::QueryState, &path_str);
    assert!(result.is_err(), "wedged daemon must produce an error");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "client must fail bounded, got {:?}",
        started.elapsed()
    );
    server.join().unwrap();
    let _ = std::fs::remove_file(&path);
}
