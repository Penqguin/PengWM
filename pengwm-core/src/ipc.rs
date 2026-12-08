use crate::command::Command;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// Command socket: one JSON `Command` per connection, one `DaemonResponse` back.
pub const COMMAND_SOCKET_PATH: &str = "/tmp/pengwm.sock";

/// The socket path a *client* connects to. `PENGWM_COMMAND_SOCKET` overrides
/// the default — a client-only escape hatch (the cli_binary test spawns the
/// real CLI against a disposable path, so `cargo test` can never unlink or
/// shadow a live daemon's socket). The daemon always binds
/// [`COMMAND_SOCKET_PATH`]; a mismatch under a stray override fails loudly
/// ("is pengwm running?") rather than silently retargeting production.
pub fn command_socket_path() -> String {
    std::env::var("PENGWM_COMMAND_SOCKET").unwrap_or_else(|_| COMMAND_SOCKET_PATH.to_string())
}

/// Send a `Command` to the daemon over the command socket and read the raw
/// `DaemonResponse` JSON back. Shared by the `pengwm` CLI client and the bar's
/// click-to-switch handler so the wire protocol has one implementation.
pub fn send_command(cmd: &Command) -> Result<String, String> {
    send_command_at(cmd, &command_socket_path())
}

/// Like [`send_command`], but against an explicit socket path (used by tests).
pub fn send_command_at(cmd: &Command, socket_path: &str) -> Result<String, String> {
    const RESPONSE_TIMEOUT: Duration = Duration::from_secs(3);

    let body = serde_json::to_string(cmd).map_err(|e| format!("serialize error: {e}"))?;

    let mut stream = UnixStream::connect(socket_path).map_err(|e| {
        format!("could not connect to daemon at {socket_path}: {e}\n       is pengwm running?")
    })?;

    stream
        .write_all(body.as_bytes())
        .map_err(|e| format!("write error: {e}"))?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .map_err(|e| format!("shutdown error: {e}"))?;
    // Bound the wait: the daemon's reply is written right after the command
    // is dequeued, so 3s is generous for a healthy daemon — and a wedged one
    // (stalled event loop) must not freeze callers forever, especially the
    // menubar's Quit flow on the main thread.
    stream
        .set_read_timeout(Some(RESPONSE_TIMEOUT))
        .map_err(|e| format!("read timeout error: {e}"))?;

    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap_or_default();
    if response.is_empty() {
        return Err("daemon did not respond in time (wedged?)".to_string());
    }
    Ok(response)
}

#[cfg(test)]
#[path = "tests/ipc.rs"]
mod tests;
