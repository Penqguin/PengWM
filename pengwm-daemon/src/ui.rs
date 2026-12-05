use std::sync::{Arc, OnceLock};

use pengwm_core::command::BarMessage;
use tokio::sync::mpsc;

/// Events emitted by the daemon state engine toward the in-process UI layer.
#[derive(Debug, Clone)]
pub enum UiEvent {
    Bar(BarMessage),
    SetMenubarEnabled(bool),
}

/// In-process UI seam replacing the legacy `BarSender` / UDS push server.
#[derive(Clone)]
pub struct UiHandle {
    sink: UiSink,
}

#[derive(Clone)]
enum UiSink {
    Noop,
    Channel(mpsc::Sender<BarMessage>),
    Callback(Arc<dyn Fn(UiEvent) + Send + Sync>),
}

impl UiHandle {
    /// Drop all UI updates (used by tests that do not inspect UI messages).
    pub fn noop() -> Self {
        Self { sink: UiSink::Noop }
    }

    /// Forward `BarMessage` payloads into a test channel.
    pub fn from_channel(tx: mpsc::Sender<BarMessage>) -> Self {
        Self {
            sink: UiSink::Channel(tx),
        }
    }

    /// Forward `UiEvent`s directly into an in-process UI controller.
    pub fn from_callback(cb: Arc<dyn Fn(UiEvent) + Send + Sync>) -> Self {
        Self {
            sink: UiSink::Callback(cb),
        }
    }

    /// Publish a `BarMessage` (`State`, `Pill`, `PillRetain`, `PillHide`).
    pub fn send(&self, msg: BarMessage) {
        match &self.sink {
            UiSink::Noop => {}
            UiSink::Channel(tx) => {
                let _ = tx.try_send(msg);
            }
            UiSink::Callback(cb) => cb(UiEvent::Bar(msg)),
        }
    }

    /// Live-toggle the status bar item on config reload.
    pub fn set_menubar_enabled(&self, enabled: bool) {
        if let UiSink::Callback(cb) = &self.sink {
            cb(UiEvent::SetMenubarEnabled(enabled));
        }
    }
}

static WAKE_HOOK: OnceLock<fn()> = OnceLock::new();

/// Register the main-loop wakeup callback used by background producers (IPC,
/// signal handler) so events wake `NSApplication.run()` immediately instead of
/// waiting for the next timer tick.
pub fn set_wake_hook(hook: fn()) {
    let _ = WAKE_HOOK.set(hook);
}

/// Wake the main loop if a hook has been registered; no-op in unit tests.
pub fn wake_main_loop() {
    if let Some(hook) = WAKE_HOOK.get() {
        hook();
    }
}
