use crate::adapter::OsAdapter;
use crate::adapter_macos::MacOsAdapter;
use crate::config::watcher::ConfigWatcher;
use crate::config::Settings;
use crate::ipc_server::IpcServer;
use crate::key_dispatch::KeyDispatcher;
use crate::state::StateManager;
use crate::ui::UiHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug)]
pub enum DaemonEvent {
    WindowCreated(pengwm_core::tree::WindowId, i32),
    WindowDestroyed(pengwm_core::tree::WindowId),
    /// A destroyed notification arrived for an element that could not be
    /// mapped to a window id (stale ref / CFEqual mismatch) — but the AX
    /// callback still knows the owning pid. `StateManager` probes that
    /// pid's listing and untracks any tracked window of it no longer
    /// listed; see `lifecycle::on_unknown_window_destroyed`.
    UnknownWindowDestroyed(i32),
    WindowFocused(pengwm_core::tree::WindowId),
    /// The full OS rect the notification callback read on its own element
    /// — the event only fires when that read succeeded, so the coords are
    /// a fresh read, not notification params (coalescing affects
    /// notification *frequency*, never these values).
    WindowMoved(pengwm_core::tree::WindowId, pengwm_core::layout::Rect),
    WindowHidden(pengwm_core::tree::WindowId),
    WindowShown(pengwm_core::tree::WindowId),

    AppLaunched(i32),
    AppTerminated(i32),
    AppActivated(i32),

    /// Passive left mouse-down coordinate from `ClickTap`.
    MouseClicked(f64, f64),

    MonitorAdded(u32),
    MonitorRemoved(u32),
    MonitorResized(u32),

    /// Machine woke from sleep: AX refs are stale, display geometry may have
    /// changed, observers may be dead. `StateManager` resyncs everything.
    SystemWoke,

    /// The user switched native Spaces (swipe, Ctrl-←/→, fullscreen
    /// transition): re-read the Space gate immediately instead of waiting
    /// for the throttled tick poll.
    SpaceChanged,

    /// A `Command` from any source. `Some(tx)` when the caller expects a
    /// `DaemonResponse` (the CLI/IPC client); `None` for fire-and-forget
    /// sources (keybinds, config watcher) that don't get a reply slot.
    Command(
        pengwm_core::command::Command,
        Option<mpsc::SyncSender<pengwm_core::command::DaemonResponse>>,
    ),
}

pub struct EventLoop {
    rx: mpsc::Receiver<DaemonEvent>,
    state: StateManager,
    config_watcher: Option<ConfigWatcher>,
    ipc: Option<IpcServer>,
    quit_flag: Option<&'static AtomicBool>,
}

impl EventLoop {
    /// Allocate the daemon event channel so callers can attach early observers
    /// (such as `ns_workspace::observe`) before `StateManager::new` runs.
    pub fn channel() -> (mpsc::SyncSender<DaemonEvent>, mpsc::Receiver<DaemonEvent>) {
        mpsc::sync_channel(256)
    }

    pub fn new(
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
    ) -> (Self, mpsc::SyncSender<DaemonEvent>) {
        Self::new_with_ui(settings, dispatcher, UiHandle::noop())
    }

    pub fn new_with_ui(
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
        ui: UiHandle,
    ) -> (Self, mpsc::SyncSender<DaemonEvent>) {
        let (tx, rx) = Self::channel();
        Self::new_with_ui_channel(settings, dispatcher, ui, rx, tx)
    }

    pub fn new_with_ui_channel(
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
        ui: UiHandle,
        rx: mpsc::Receiver<DaemonEvent>,
        tx: mpsc::SyncSender<DaemonEvent>,
    ) -> (Self, mpsc::SyncSender<DaemonEvent>) {
        let event_tx = tx.clone();
        let os: Box<dyn OsAdapter> =
            Box::new(MacOsAdapter::with_callback(Box::new(move |event| {
                if event_tx.try_send(event).is_ok() {
                    crate::ui::wake_main_loop();
                }
            })));
        let watcher = Some(ConfigWatcher::new(crate::config::config_file_path()));
        Self::assemble(settings, dispatcher, os, rx, tx, ui, watcher)
    }

    /// Test seam: inject a pre-built adapter (e.g. `TestAdapter`) so the loop
    /// can be exercised without macOS FFI using the caller-provided `settings`.
    pub fn new_with_adapter(
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
        os: Box<dyn OsAdapter>,
        rx: mpsc::Receiver<DaemonEvent>,
        tx: mpsc::SyncSender<DaemonEvent>,
    ) -> (Self, mpsc::SyncSender<DaemonEvent>) {
        Self::assemble(settings, dispatcher, os, rx, tx, UiHandle::noop(), None)
    }

    /// The construction both entry points share.
    fn assemble(
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
        os: Box<dyn OsAdapter>,
        rx: mpsc::Receiver<DaemonEvent>,
        tx: mpsc::SyncSender<DaemonEvent>,
        ui: UiHandle,
        config_watcher: Option<ConfigWatcher>,
    ) -> (Self, mpsc::SyncSender<DaemonEvent>) {
        // Exclude our own pid so StateManager never tries to manage, observe,
        // or tile the daemon's own transient pill `HudWindow`s.
        let excluded_pids = vec![std::process::id() as i32];
        let state = StateManager::new(tx.clone(), settings, dispatcher, os, ui, excluded_pids);
        (
            Self {
                rx,
                state,
                config_watcher,
                ipc: None,
                quit_flag: None,
            },
            tx,
        )
    }

    /// Attach a thread-0 [`IpcServer`] so [`drain_and_tick`] flushes replies,
    /// evicts idle clients, and drives `SocketGuard::tick`.
    pub fn attach_ipc_server(&mut self, ipc: IpcServer) {
        self.ipc = Some(ipc);
    }

    /// Register an external quit flag polled by [`run_sync`] (used by the
    /// non-macOS `sigaction` signal handler).
    pub fn set_quit_flag(&mut self, flag: &'static AtomicBool) {
        self.quit_flag = Some(flag);
    }

    /// Drain all queued mpsc messages, run `on_tick()`, poll `ConfigWatcher`,
    /// and tick any attached `IpcServer`.
    /// Returns `false` if the channel is disconnected or a shutdown was requested.
    pub fn drain_and_tick(&mut self) -> bool {
        loop {
            match self.rx.try_recv() {
                Ok(event) => {
                    self.dispatch(event);
                    if self.state.shutdown_requested() {
                        if let Some(ipc) = self.ipc.as_mut() {
                            ipc.tick(Instant::now());
                        }
                        return false;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.state.on_tick();
                    if self.state.shutdown_requested() {
                        if let Some(ipc) = self.ipc.as_mut() {
                            ipc.tick(Instant::now());
                        }
                        return false;
                    }
                    let now = Instant::now();
                    if let Some(watcher) = self.config_watcher.as_mut() {
                        if watcher.poll(now) {
                            self.dispatch(DaemonEvent::Command(
                                pengwm_core::command::Command::ReloadConfig,
                                None,
                            ));
                        }
                    }
                    if let Some(ipc) = self.ipc.as_mut() {
                        ipc.tick(now);
                    }
                    return !self.state.shutdown_requested();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    log::error!("Event loop channel closed");
                    return false;
                }
            }
        }
    }

    /// Run one iteration of the event loop: let the CFRunLoop process one source,
    /// then drain all queued mpsc messages. Returns `false` if the channel is
    /// disconnected or a shutdown was requested.
    pub fn pump(&mut self) -> bool {
        crate::macos::cf::run_loop_pump(0.05);
        self.drain_and_tick()
    }

    /// Run the event loop synchronously on the current thread.
    ///
    /// Dispatches macOS events from the CFRunLoop (AXObserver, CGEventTap, NSWorkspace)
    /// and drains the mpsc channel between each run loop iteration. Returns when
    /// the channel disconnects or a shutdown was requested (`Command::Quit`).
    pub fn run_sync(&mut self) {
        loop {
            if self
                .quit_flag
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                if !self.state.shutdown_requested() {
                    self.dispatch(DaemonEvent::Command(
                        pengwm_core::command::Command::Quit,
                        None,
                    ));
                }
                break;
            }
            if !self.pump() {
                break;
            }
        }
    }

    fn dispatch(&mut self, event: DaemonEvent) {
        match event {
            DaemonEvent::WindowCreated(id, pid) => self.state.on_window_created(id, pid),
            DaemonEvent::WindowDestroyed(id) => self.state.on_window_destroyed(id),
            DaemonEvent::UnknownWindowDestroyed(pid) => self.state.on_unknown_window_destroyed(pid),
            DaemonEvent::WindowFocused(id) => self.state.on_window_focused_event(id),
            DaemonEvent::WindowMoved(id, rect) => self.state.on_window_moved(id, rect),
            DaemonEvent::WindowHidden(id) => self.state.on_window_hidden(id),
            DaemonEvent::WindowShown(id) => self.state.on_window_shown(id),
            DaemonEvent::AppLaunched(pid) => self.state.on_app_launched(pid),
            DaemonEvent::AppTerminated(pid) => self.state.on_app_terminated(pid),
            DaemonEvent::AppActivated(pid) => self.state.on_app_activated(pid),
            DaemonEvent::MouseClicked(x, y) => self.state.on_mouse_clicked(x, y),
            DaemonEvent::MonitorAdded(id) => self.state.on_monitor_added(id),
            DaemonEvent::MonitorRemoved(id) => self.state.on_monitor_removed(id),
            DaemonEvent::MonitorResized(id) => self.state.on_monitor_resized(id),
            DaemonEvent::SystemWoke => self.state.on_system_woke(),
            DaemonEvent::SpaceChanged => self.state.on_space_changed(),
            DaemonEvent::Command(cmd, rtx) => self.state.on_command(cmd, rtx),
        }
    }
}
