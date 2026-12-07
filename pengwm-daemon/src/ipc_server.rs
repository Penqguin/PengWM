use std::cell::RefCell;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use pengwm_core::command::{Command, DaemonResponse};

use crate::event_loop::DaemonEvent;
use crate::socket_guard::{bind_first, SocketGuard};

/// How long an idle client may remain in `Reading` (or stalled in `Writing`)
/// before being reaped on tick. Legitimate CLI clients connect, write, and
/// `shutdown(Write)` in milliseconds.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// How often `SocketGuard::tick` checks socket path identity for self-healing.
const GUARD_TICK_INTERVAL: Duration = Duration::from_secs(2);

/// Maximum concurrent IPC client connections.
pub const MAX_CLIENTS: usize = 32;

/// Maximum serialized request payload accepted from one IPC client (64 KiB).
pub const MAX_REQUEST_BYTES: usize = 65_536;

const OVERSIZE_ERROR_MSG: &str = "Request exceeds 64 KiB limit";

pub use pengwm_core::ipc::COMMAND_SOCKET_PATH as DEFAULT_SOCKET_PATH;

/// True when a live daemon answers on `path`.
pub fn daemon_already_running_at(path: &str) -> bool {
    UnixStream::connect(path).is_ok()
}

/// Check the default command socket for a live daemon.
pub fn daemon_already_running() -> bool {
    daemon_already_running_at(DEFAULT_SOCKET_PATH)
}

#[cfg(target_os = "macos")]
mod cf_driver {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::os::unix::io::RawFd;
    use std::rc::Weak;
    use std::sync::Arc;
    use std::time::Instant;

    use core_foundation_sys::base::{kCFAllocatorDefault, CFIndex};
    use core_foundation_sys::data::CFDataRef;
    use core_foundation_sys::runloop::{
        kCFRunLoopCommonModes, CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRef,
        CFRunLoopRemoveSource, CFRunLoopSourceInvalidate, CFRunLoopSourceRef,
    };
    use core_foundation_sys::socket::{
        kCFSocketAutomaticallyReenableReadCallBack, kCFSocketReadCallBack, kCFSocketWriteCallBack,
        CFSocketCallBackType, CFSocketContext, CFSocketCreateRunLoopSource,
        CFSocketCreateWithNative, CFSocketDisableCallBacks, CFSocketEnableCallBacks,
        CFSocketInvalidate, CFSocketRef, CFSocketSetSocketFlags,
    };

    use super::IpcServerInner;
    use crate::macos::cf::{CFRef, CFStringRef};

    thread_local! {
        static IPC_SERVERS: std::cell::RefCell<HashMap<u64, Weak<std::cell::RefCell<IpcServerInner>>>> =
            std::cell::RefCell::new(HashMap::new());
    }

    pub(super) fn register_server(
        id: u64,
        inner: &std::rc::Rc<std::cell::RefCell<IpcServerInner>>,
    ) {
        IPC_SERVERS.with(|cell| {
            cell.borrow_mut().insert(id, std::rc::Rc::downgrade(inner));
        });
    }

    pub(super) fn unregister_server(id: u64) {
        IPC_SERVERS.with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut() {
                map.remove(&id);
            }
        });
    }

    struct CallbackTag {
        server_id: u64,
        client_id: Option<u64>,
    }

    extern "C" fn tag_retain(info: *const c_void) -> *const c_void {
        if !info.is_null() {
            unsafe { Arc::increment_strong_count(info as *const CallbackTag) };
        }
        info
    }

    extern "C" fn tag_release(info: *const c_void) {
        if !info.is_null() {
            unsafe { Arc::decrement_strong_count(info as *const CallbackTag) };
        }
    }

    extern "C" fn tag_copy_description(_info: *const c_void) -> CFStringRef {
        std::ptr::null()
    }

    extern "C" fn socket_callback(
        _s: CFSocketRef,
        cb_type: CFSocketCallBackType,
        _address: CFDataRef,
        _cdata: *const c_void,
        info: *mut c_void,
    ) {
        if info.is_null() {
            return;
        }
        let tag = unsafe { &*(info as *const CallbackTag) };
        let weak = IPC_SERVERS.with(|cell| cell.borrow().get(&tag.server_id).cloned());
        if let Some(rc) = weak.and_then(|w| w.upgrade()) {
            if let Ok(mut inner) = rc.try_borrow_mut() {
                let now = Instant::now();
                match tag.client_id {
                    None => inner.accept_pending(now),
                    Some(cid) => {
                        if (cb_type & kCFSocketReadCallBack as CFSocketCallBackType) != 0 {
                            inner.drive_client_read(cid, now);
                        }
                        if (cb_type & kCFSocketWriteCallBack as CFSocketCallBackType) != 0 {
                            inner.drive_client_write(cid, now);
                        }
                    }
                }
            }
        }
    }

    pub(super) struct CfSocketWatch {
        socket: CFRef<CFSocketRef>,
        source: CFRef<CFRunLoopSourceRef>,
        run_loop: CFRef<CFRunLoopRef>,
    }

    impl CfSocketWatch {
        pub(super) fn attach(
            fd: RawFd,
            server_id: u64,
            client_id: Option<u64>,
            callback_types: CFSocketCallBackType,
        ) -> Option<Self> {
            let tag = Arc::new(CallbackTag {
                server_id,
                client_id,
            });
            let ctx = CFSocketContext {
                version: 0,
                info: Arc::as_ptr(&tag) as *mut c_void,
                retain: tag_retain,
                release: tag_release,
                copyDescription: tag_copy_description,
            };
            unsafe {
                let socket = CFRef::from_create(CFSocketCreateWithNative(
                    kCFAllocatorDefault,
                    fd,
                    callback_types,
                    socket_callback,
                    &ctx,
                ))?;
                drop(tag);
                // Clear `kCFSocketCloseOnInvalidate` so Rust's `UnixListener`/`UnixStream`
                // retains sole close ownership of the native fd.
                CFSocketSetSocketFlags(socket.ptr(), kCFSocketAutomaticallyReenableReadCallBack);
                if (callback_types & kCFSocketWriteCallBack as CFSocketCallBackType) != 0 {
                    CFSocketDisableCallBacks(
                        socket.ptr(),
                        kCFSocketWriteCallBack as CFSocketCallBackType,
                    );
                }
                let Some(source) = CFRef::from_create(CFSocketCreateRunLoopSource(
                    kCFAllocatorDefault,
                    socket.ptr(),
                    0 as CFIndex,
                )) else {
                    CFSocketInvalidate(socket.ptr());
                    return None;
                };
                let Some(run_loop) = CFRef::from_get(CFRunLoopGetCurrent()) else {
                    CFRunLoopSourceInvalidate(source.ptr());
                    CFSocketInvalidate(socket.ptr());
                    return None;
                };
                CFRunLoopAddSource(run_loop.ptr(), source.ptr(), kCFRunLoopCommonModes);
                Some(Self {
                    socket,
                    source,
                    run_loop,
                })
            }
        }

        pub(super) fn disable_read(&self) {
            unsafe {
                CFSocketDisableCallBacks(
                    self.socket.ptr(),
                    kCFSocketReadCallBack as CFSocketCallBackType,
                )
            };
        }

        pub(super) fn enable_write(&self) {
            unsafe {
                CFSocketEnableCallBacks(
                    self.socket.ptr(),
                    kCFSocketWriteCallBack as CFSocketCallBackType,
                )
            };
        }
    }

    impl Drop for CfSocketWatch {
        fn drop(&mut self) {
            unsafe {
                CFRunLoopRemoveSource(
                    self.run_loop.ptr(),
                    self.source.ptr(),
                    kCFRunLoopCommonModes,
                );
                CFRunLoopSourceInvalidate(self.source.ptr());
                CFSocketInvalidate(self.socket.ptr());
            }
        }
    }
}

enum ClientPhase {
    Reading {
        buf: Vec<u8>,
        last_activity: Instant,
    },
    WaitingForReply {
        rx: mpsc::Receiver<DaemonResponse>,
    },
    Writing {
        buf: Vec<u8>,
        offset: usize,
        last_activity: Instant,
    },
}

struct ClientConn {
    id: u64,
    // Declared BEFORE `stream` so `CFSocketInvalidate` always runs before `close(fd)`.
    #[cfg(target_os = "macos")]
    cf_watch: Option<cf_driver::CfSocketWatch>,
    stream: UnixStream,
    phase: ClientPhase,
}

impl ClientConn {
    fn is_reading(&self) -> bool {
        matches!(self.phase, ClientPhase::Reading { .. })
    }

    fn is_waiting_for_reply(&self) -> bool {
        matches!(self.phase, ClientPhase::WaitingForReply { .. })
    }

    fn is_writing(&self) -> bool {
        matches!(self.phase, ClientPhase::Writing { .. })
    }

    fn is_expired(&self, now: Instant) -> bool {
        match &self.phase {
            ClientPhase::Reading { last_activity, .. }
            | ClientPhase::Writing { last_activity, .. } => {
                now.saturating_duration_since(*last_activity) >= READ_TIMEOUT
            }
            ClientPhase::WaitingForReply { .. } => false,
        }
    }
}

static NEXT_SERVER_ID: AtomicU64 = AtomicU64::new(1);

struct IpcServerInner {
    server_id: u64,
    #[cfg(target_os = "macos")]
    cf_mode: bool,
    event_tx: mpsc::SyncSender<DaemonEvent>,
    guard: SocketGuard,
    last_guard_tick: Instant,
    next_client_id: u64,
    // Declared BEFORE `listener` so all `cf_watch`es invalidate before their fds close.
    clients: Vec<ClientConn>,
    #[cfg(target_os = "macos")]
    listener_watch: Option<cf_driver::CfSocketWatch>,
    listener: UnixListener,
}

impl Drop for IpcServerInner {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if self.cf_mode {
            cf_driver::unregister_server(self.server_id);
        }
        self.clients.clear();
        #[cfg(target_os = "macos")]
        {
            self.listener_watch = None;
        }
    }
}

impl IpcServerInner {
    fn accept_pending(&mut self, now: Instant) {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if self.clients.len() >= MAX_CLIENTS {
                        log::warn!("IPC client limit ({MAX_CLIENTS}) reached, dropping connection");
                        drop(stream);
                        continue;
                    }
                    if let Err(e) = stream.set_nonblocking(true) {
                        log::warn!("Failed to set IPC client nonblocking: {e}");
                        drop(stream);
                        continue;
                    }
                    let id = self.next_client_id;
                    self.next_client_id += 1;

                    #[cfg(target_os = "macos")]
                    let cf_watch = if self.cf_mode {
                        use core_foundation_sys::socket::{
                            kCFSocketReadCallBack, kCFSocketWriteCallBack, CFSocketCallBackType,
                        };
                        let Some(watch) = cf_driver::CfSocketWatch::attach(
                            stream.as_raw_fd(),
                            self.server_id,
                            Some(id),
                            (kCFSocketReadCallBack | kCFSocketWriteCallBack)
                                as CFSocketCallBackType,
                        ) else {
                            log::warn!("Failed to attach CFSocket for IPC client {id}, dropping");
                            drop(stream);
                            continue;
                        };
                        Some(watch)
                    } else {
                        None
                    };

                    self.clients.push(ClientConn {
                        id,
                        #[cfg(target_os = "macos")]
                        cf_watch,
                        stream,
                        phase: ClientPhase::Reading {
                            buf: Vec::new(),
                            last_activity: now,
                        },
                    });
                    // Drain any payload already buffered at accept time.
                    self.drive_client_read(id, now);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => {
                    log::error!("UDS accept error: {e}");
                    break;
                }
            }
        }
    }

    fn drive_client_read(&mut self, client_id: u64, now: Instant) {
        let Some(idx) = self.clients.iter().position(|c| c.id == client_id) else {
            return;
        };
        if !self.clients[idx].is_reading() {
            return;
        }

        let mut tmp = [0u8; 4096];
        let mut finished_payload: Option<Vec<u8>> = None;
        let mut oversize = false;
        let mut read_error = false;

        loop {
            let client = &mut self.clients[idx];
            match client.stream.read(&mut tmp) {
                Ok(0) => {
                    if let ClientPhase::Reading { buf, .. } = &mut client.phase {
                        finished_payload = Some(std::mem::take(buf));
                    }
                    break;
                }
                Ok(n) => {
                    if let ClientPhase::Reading { buf, last_activity } = &mut client.phase {
                        *last_activity = now;
                        if buf.len() + n > MAX_REQUEST_BYTES {
                            oversize = true;
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => {
                    log::warn!("UDS read error: {e}");
                    read_error = true;
                    break;
                }
            }
        }

        if read_error {
            self.clients.remove(idx);
            return;
        }

        if oversize {
            log::warn!("IPC client {client_id} exceeded {MAX_REQUEST_BYTES} byte limit, closing");
            let resp = serde_json::to_vec(&DaemonResponse::Error {
                message: OVERSIZE_ERROR_MSG.into(),
            })
            .unwrap_or_default();
            self.transition_to_writing(idx, resp, now);
            self.drive_client_write(client_id, now);
            return;
        }

        let Some(buf) = finished_payload else {
            return;
        };
        if buf.is_empty() {
            self.clients.remove(idx);
            return;
        }

        let cmd: Command = match serde_json::from_slice(&buf) {
            Ok(c) => c,
            Err(e) => {
                let resp = serde_json::to_vec(&DaemonResponse::Error {
                    message: format!("Invalid JSON: {e}"),
                })
                .unwrap_or_default();
                self.transition_to_writing(idx, resp, now);
                self.drive_client_write(client_id, now);
                return;
            }
        };

        let (resp_tx, resp_rx) = mpsc::sync_channel(1);
        match self
            .event_tx
            .try_send(DaemonEvent::Command(cmd, Some(resp_tx)))
        {
            Ok(()) => {
                #[cfg(target_os = "macos")]
                if let Some(ref w) = self.clients[idx].cf_watch {
                    w.disable_read();
                }
                self.clients[idx].phase = ClientPhase::WaitingForReply { rx: resp_rx };
                crate::ui::wake_main_loop();
            }
            Err(mpsc::TrySendError::Full(_)) => {
                let resp = serde_json::to_vec(&DaemonResponse::Error {
                    message: "Daemon event queue full".into(),
                })
                .unwrap_or_default();
                self.transition_to_writing(idx, resp, now);
                self.drive_client_write(client_id, now);
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.clients.remove(idx);
            }
        }
    }

    fn transition_to_writing(&mut self, idx: usize, buf: Vec<u8>, now: Instant) {
        #[cfg(target_os = "macos")]
        if let Some(ref w) = self.clients[idx].cf_watch {
            w.disable_read();
        }
        self.clients[idx].phase = ClientPhase::Writing {
            buf,
            offset: 0,
            last_activity: now,
        };
    }

    fn drive_client_write(&mut self, client_id: u64, now: Instant) {
        let Some(idx) = self.clients.iter().position(|c| c.id == client_id) else {
            return;
        };
        if !self.clients[idx].is_writing() {
            return;
        }

        let mut close_now = false;
        let mut need_write_cb = false;

        {
            let client = &mut self.clients[idx];
            if let ClientPhase::Writing {
                buf,
                offset,
                last_activity,
            } = &mut client.phase
            {
                while *offset < buf.len() {
                    match client.stream.write(&buf[*offset..]) {
                        Ok(0) => {
                            close_now = true;
                            break;
                        }
                        Ok(n) => {
                            *offset += n;
                            *last_activity = now;
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            need_write_cb = true;
                            break;
                        }
                        Err(e) => {
                            log::debug!("UDS write error: {e}");
                            close_now = true;
                            break;
                        }
                    }
                }
                if *offset >= buf.len() {
                    close_now = true;
                }
            }
        }

        if close_now {
            self.clients.remove(idx);
        } else if need_write_cb {
            #[cfg(target_os = "macos")]
            if let Some(ref w) = self.clients[idx].cf_watch {
                w.enable_write();
            }
        }
    }

    fn tick(&mut self, now: Instant) {
        // 1. Drain replies from `StateManager` and flush them immediately.
        let mut ready: Vec<(u64, Result<Vec<u8>, ()>)> = Vec::new();
        for client in &self.clients {
            if let ClientPhase::WaitingForReply { rx } = &client.phase {
                match rx.try_recv() {
                    Ok(response) => {
                        let json = serde_json::to_vec(&response).unwrap_or_default();
                        ready.push((client.id, Ok(json)));
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        ready.push((client.id, Err(())));
                    }
                }
            }
        }
        for (cid, outcome) in ready {
            let Some(idx) = self.clients.iter().position(|c| c.id == cid) else {
                continue;
            };
            match outcome {
                Ok(json) => {
                    self.transition_to_writing(idx, json, now);
                    self.drive_client_write(cid, now);
                }
                Err(()) => {
                    self.clients.remove(idx);
                }
            }
        }

        // 2. Evict clients whose idle read (or stalled write) timeout expired.
        self.clients.retain(|c| !c.is_expired(now));

        // 3. Reclaim socket path if removed/stolen on a 2 s cadence.
        if now.saturating_duration_since(self.last_guard_tick) >= GUARD_TICK_INTERVAL {
            self.last_guard_tick = now;
            if let Some(fresh) = self.guard.tick(now) {
                let _ = fresh.set_nonblocking(true);
                #[cfg(target_os = "macos")]
                {
                    // Invalidate old CFSocket BEFORE dropping the old UnixListener.
                    self.listener_watch = None;
                }
                self.listener = fresh;
                #[cfg(target_os = "macos")]
                if self.cf_mode {
                    self.listener_watch = cf_driver::CfSocketWatch::attach(
                        self.listener.as_raw_fd(),
                        self.server_id,
                        None,
                        core_foundation_sys::socket::kCFSocketReadCallBack
                            as core_foundation_sys::socket::CFSocketCallBackType,
                    );
                }
                log::info!("UDS listener rebound");
            }
        }
    }
}

/// Non-blocking Unix domain socket IPC server state machine.
///
/// On macOS (`bind_cf`), the listener and active client descriptors attach
/// directly to thread 0's `CFRunLoop` via `CFSocket` (0 background threads).
/// On non-macOS and in `start_ipc_server_with_path`, a thin `poll(2)` loop
/// drives the exact same state machine.
pub struct IpcServer {
    inner: Rc<RefCell<IpcServerInner>>,
}

impl IpcServer {
    fn bind_internal(
        event_tx: mpsc::SyncSender<DaemonEvent>,
        socket_path: &str,
        cf_mode: bool,
    ) -> Option<Self> {
        let listener = bind_first(socket_path, "IPC server").ok()?;
        log::info!("UDS listener bound to {socket_path}");

        let guard = SocketGuard::capture(socket_path);
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");

        let server_id = NEXT_SERVER_ID.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let inner = Rc::new(RefCell::new(IpcServerInner {
            server_id,
            #[cfg(target_os = "macos")]
            cf_mode,
            event_tx,
            guard,
            last_guard_tick: now,
            next_client_id: 1,
            clients: Vec::new(),
            #[cfg(target_os = "macos")]
            listener_watch: None,
            listener,
        }));

        #[cfg(target_os = "macos")]
        if cf_mode {
            cf_driver::register_server(server_id, &inner);
            let listener_fd = inner.borrow().listener.as_raw_fd();
            let watch = cf_driver::CfSocketWatch::attach(
                listener_fd,
                server_id,
                None,
                core_foundation_sys::socket::kCFSocketReadCallBack
                    as core_foundation_sys::socket::CFSocketCallBackType,
            );
            inner.borrow_mut().listener_watch = watch;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = cf_mode;

        Some(Self { inner })
    }

    /// Bind a non-blocking `IpcServer` driven externally (e.g. via `poll(2)` or tests).
    pub fn bind(event_tx: mpsc::SyncSender<DaemonEvent>, socket_path: &str) -> Option<Self> {
        Self::bind_internal(event_tx, socket_path, false)
    }

    /// Bind a non-blocking `IpcServer` and attach its listener and active
    /// clients directly to the current thread's `CFRunLoop` (thread 0).
    #[cfg(target_os = "macos")]
    pub fn bind_cf(event_tx: mpsc::SyncSender<DaemonEvent>, socket_path: &str) -> Option<Self> {
        Self::bind_internal(event_tx, socket_path, true)
    }

    /// Start the thread-0 `CFRunLoop` IPC server on [`DEFAULT_SOCKET_PATH`].
    #[cfg(target_os = "macos")]
    pub fn start_on_run_loop(event_tx: mpsc::SyncSender<DaemonEvent>) -> Option<Self> {
        Self::bind_cf(event_tx, DEFAULT_SOCKET_PATH)
    }

    /// Accept any pending connections on the non-blocking listener.
    pub fn accept_pending(&mut self, now: Instant) {
        self.inner.borrow_mut().accept_pending(now);
    }

    /// Drain replies, evict idle clients, and run the 2 s `SocketGuard::tick`.
    pub fn tick(&mut self, now: Instant) {
        self.inner.borrow_mut().tick(now);
    }

    /// Number of currently tracked client connections.
    pub fn client_count(&self) -> usize {
        self.inner.borrow().clients.len()
    }

    fn collect_pollfds(&self, fds: &mut Vec<libc::pollfd>, targets: &mut Vec<(u64, bool, bool)>) {
        fds.clear();
        targets.clear();
        let inner = self.inner.borrow();
        fds.push(libc::pollfd {
            fd: inner.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        for client in &inner.clients {
            if client.is_reading() {
                fds.push(libc::pollfd {
                    fd: client.stream.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                targets.push((client.id, true, false));
            } else if client.is_writing() {
                fds.push(libc::pollfd {
                    fd: client.stream.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                });
                targets.push((client.id, false, true));
            }
        }
    }

    fn has_waiting_clients(&self) -> bool {
        self.inner
            .borrow()
            .clients
            .iter()
            .any(ClientConn::is_waiting_for_reply)
    }

    fn drive_read(&mut self, client_id: u64, now: Instant) {
        self.inner.borrow_mut().drive_client_read(client_id, now);
    }

    fn drive_write(&mut self, client_id: u64, now: Instant) {
        self.inner.borrow_mut().drive_client_write(client_id, now);
    }
}

pub fn start_ipc_server(event_tx: mpsc::SyncSender<DaemonEvent>) {
    start_ipc_server_with_path(event_tx, DEFAULT_SOCKET_PATH);
}

/// Thin `poll(2)` driver around the non-blocking [`IpcServer`] state machine,
/// used on non-macOS targets and in `ipc_integration` tests.
pub fn start_ipc_server_with_path(event_tx: mpsc::SyncSender<DaemonEvent>, socket_path: &str) {
    let Some(mut server) = IpcServer::bind(event_tx, socket_path) else {
        return;
    };

    let mut fds = Vec::with_capacity(MAX_CLIENTS + 1);
    let mut targets = Vec::with_capacity(MAX_CLIENTS);

    loop {
        server.collect_pollfds(&mut fds, &mut targets);
        let timeout_ms = if server.has_waiting_clients() { 5 } else { 250 };
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        let now = Instant::now();
        if rc > 0 {
            if fds[0].revents & libc::POLLIN != 0 {
                server.accept_pending(now);
            }
            for (idx, &(cid, want_read, want_write)) in targets.iter().enumerate() {
                let revents = fds[idx + 1].revents;
                if revents == 0 {
                    continue;
                }
                if want_read && (revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0) {
                    server.drive_read(cid, now);
                }
                if want_write && (revents & (libc::POLLOUT | libc::POLLHUP | libc::POLLERR) != 0) {
                    server.drive_write(cid, now);
                }
            }
        }
        server.tick(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_sock(tag: &str) -> String {
        let p =
            std::env::temp_dir().join(format!("pengwm-ipc-unit-{tag}-{}.sock", std::process::id()));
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
}
