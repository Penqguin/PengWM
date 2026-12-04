use crate::adapter::OsAdapter;
use crate::adapter_macos::MacOsAdapter;
use crate::bar_server::{spawn_bar_server, BarSender};
use crate::config::watcher::ConfigWatcher;
use crate::config::Settings;
use crate::key_dispatch::KeyDispatcher;
use crate::state::StateManager;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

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
        Option<mpsc::Sender<pengwm_core::command::DaemonResponse>>,
    ),
}

pub struct EventLoop {
    rx: mpsc::Receiver<DaemonEvent>,
    state: StateManager,
    config_watcher: Option<ConfigWatcher>,
}

impl EventLoop {
    pub fn new(
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
    ) -> (Self, mpsc::Sender<DaemonEvent>) {
        let (tx, rx) = mpsc::channel(256);
        let event_tx = tx.clone();
        // One state channel server for the menubar's workspace status.
        let bar_sender = crate::bar_server::spawn_bar_server();
        let os: Box<dyn OsAdapter> =
            Box::new(MacOsAdapter::with_callback(Box::new(move |event| {
                let _ = event_tx.try_send(event);
            })));
        let watcher = Some(ConfigWatcher::new(crate::config::config_file_path()));
        Self::assemble(
            settings,
            dispatcher,
            os,
            rx,
            tx.clone(),
            bar_sender,
            watcher,
        )
    }

    /// Test seam: inject a pre-built adapter (e.g. `TestAdapter`) so the loop
    /// can be exercised without macOS FFI using the caller-provided `settings`.
    pub fn new_with_adapter(
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
        os: Box<dyn OsAdapter>,
        rx: mpsc::Receiver<DaemonEvent>,
        tx: mpsc::Sender<DaemonEvent>,
    ) -> (Self, mpsc::Sender<DaemonEvent>) {
        let bar_sender: BarSender = spawn_bar_server();
        Self::assemble(settings, dispatcher, os, rx, tx, bar_sender, None)
    }

    /// The construction both entry points share. `bar_sender` arrives
    /// from the caller so the daemon-side adapter and the state agree on
    /// ONE server instance.
    fn assemble(
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
        os: Box<dyn OsAdapter>,
        rx: mpsc::Receiver<DaemonEvent>,
        tx: mpsc::Sender<DaemonEvent>,
        bar_sender: BarSender,
        config_watcher: Option<ConfigWatcher>,
    ) -> (Self, mpsc::Sender<DaemonEvent>) {
        let menubar_pid = if settings.menubar.enabled && !cfg!(test) {
            spawn_menubar_process()
        } else {
            log::info!("menubar.enabled=false — not spawning pengwm-menubar");
            None
        };
        // The shared key dispatcher: the event tap queries/advances it per
        // keystroke and `StateManager::reload_config` updates it atomically.
        let excluded_pids = menubar_pid.into_iter().collect::<Vec<_>>();
        let state = StateManager::new(
            tx.clone(),
            settings,
            dispatcher,
            os,
            bar_sender,
            excluded_pids,
        );
        (
            Self {
                rx,
                state,
                config_watcher,
            },
            tx,
        )
    }

    /// Run one iteration of the event loop: let the CFRunLoop process one source,
    /// then drain all queued mpsc messages. Returns `false` if the channel is
    /// disconnected or a shutdown was requested.
    pub fn pump(&mut self) -> bool {
        crate::macos::cf::run_loop_pump(0.05);
        loop {
            match self.rx.try_recv() {
                Ok(event) => {
                    self.dispatch(event);
                    if self.state.shutdown_requested() {
                        return false;
                    }
                }
                Err(mpsc::error::TryRecvError::Empty) => {
                    self.state.on_tick();
                    if self.state.shutdown_requested() {
                        return false;
                    }
                    if let Some(watcher) = self.config_watcher.as_mut() {
                        if watcher.poll(std::time::Instant::now()) {
                            self.dispatch(DaemonEvent::Command(
                                pengwm_core::command::Command::ReloadConfig,
                                None,
                            ));
                        }
                    }
                    return !self.state.shutdown_requested();
                }
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    log::error!("Event loop channel closed");
                    return false;
                }
            }
        }
    }

    /// Run the event loop synchronously on the current thread.
    ///
    /// Dispatches macOS events from the CFRunLoop (AXObserver, CGEventTap, NSWorkspace)
    /// and drains the mpsc channel between each run loop iteration. Returns when
    /// the channel disconnects or a shutdown was requested (`Command::Quit`).
    pub fn run_sync(&mut self) {
        while self.pump() {}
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
            DaemonEvent::MonitorAdded(id) => self.state.on_monitor_added(id),
            DaemonEvent::MonitorRemoved(id) => self.state.on_monitor_removed(id),
            DaemonEvent::MonitorResized(id) => self.state.on_monitor_resized(id),
            DaemonEvent::SystemWoke => self.state.on_system_woke(),
            DaemonEvent::SpaceChanged => self.state.on_space_changed(),
            DaemonEvent::Command(cmd, rtx) => self.state.on_command(cmd, rtx),
        }
    }
}

fn candidate_paths(binary: &str, env_var: &str) -> Vec<std::path::PathBuf> {
    let mut v = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            v.push(dir.join(binary));
        }
    }
    if let Ok(path) = std::env::var(env_var) {
        v.push(path.into());
    }
    v.push(binary.into());
    v
}

/// The menubar is the daemon's only UI child process (the old egui bar was
/// removed). Excluded so its status item is never tiled.
fn spawn_menubar_process() -> Option<i32> {
    spawn_child_process(
        "pengwm-menubar",
        &candidate_paths("pengwm-menubar", "PENGWM_MENUBAR_PATH"),
    )
}

/// Try each candidate in order and spawn the first that runs, returning its
/// pid. Reaps the child when the daemon exits so it doesn't linger.
fn spawn_child_process(name: &str, candidates: &[std::path::PathBuf]) -> Option<i32> {
    for candidate in candidates {
        match std::process::Command::new(candidate).spawn() {
            Ok(mut child) => {
                let pid = child.id() as i32;
                log::info!(
                    "Spawned {} (pid {}) from {}",
                    name,
                    pid,
                    candidate.display()
                );
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Some(pid);
            }
            Err(e) => {
                log::debug!(
                    "Could not spawn {} from {}: {}",
                    name,
                    candidate.display(),
                    e
                );
            }
        }
    }
    log::warn!(
        "{} not found. Install it next to pengwm or set its _PATH env var.",
        name
    );
    None
}
