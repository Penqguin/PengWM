use std::sync::mpsc;
use std::sync::{Arc, OnceLock};

use pengwm_core::command::BarMessage;

use crate::config::Settings;

/// Startup-selected daemon runtime mode (ADR-0012).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeMode {
    /// At least one UI surface (`[menubar] enabled` or `pill_enabled`) is
    /// enabled at startup; runs `NSApplication.run()`.
    Ui,
    /// Both `[menubar] enabled` and `pill_enabled` are `false` at startup;
    /// skips `NSApplication.run()`, `menubar`, and `hud`, running directly on
    /// `CFRunLoopRunInMode`.
    Headless,
}

impl RuntimeMode {
    /// Classify startup runtime mode from configuration.
    pub fn from_settings(settings: &Settings) -> Self {
        if !settings.menubar.enabled && !settings.pill_enabled {
            Self::Headless
        } else {
            Self::Ui
        }
    }
}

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
    Headless,
    Channel(mpsc::SyncSender<BarMessage>),
    Callback(Arc<dyn Fn(UiEvent) + Send + Sync>),
}

impl UiHandle {
    /// Drop all UI updates (used by tests that do not inspect UI messages).
    pub fn noop() -> Self {
        Self { sink: UiSink::Noop }
    }

    /// Headless runtime handle: suppresses UI emission and marks `reload-config`
    /// transitions to UI surfaces as requiring a daemon restart.
    pub fn headless() -> Self {
        Self {
            sink: UiSink::Headless,
        }
    }

    /// True only when the daemon started in Headless mode.
    pub fn is_headless(&self) -> bool {
        matches!(self.sink, UiSink::Headless)
    }

    /// Forward `BarMessage` payloads into a test channel.
    pub fn from_channel(tx: mpsc::SyncSender<BarMessage>) -> Self {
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
            UiSink::Noop | UiSink::Headless => {}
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_mode_classifies_all_four_ui_combinations() {
        let mut settings = Settings::default();

        settings.menubar.enabled = true;
        settings.pill_enabled = true;
        assert_eq!(RuntimeMode::from_settings(&settings), RuntimeMode::Ui);

        settings.menubar.enabled = true;
        settings.pill_enabled = false;
        assert_eq!(RuntimeMode::from_settings(&settings), RuntimeMode::Ui);

        settings.menubar.enabled = false;
        settings.pill_enabled = true;
        assert_eq!(RuntimeMode::from_settings(&settings), RuntimeMode::Ui);

        settings.menubar.enabled = false;
        settings.pill_enabled = false;
        assert_eq!(RuntimeMode::from_settings(&settings), RuntimeMode::Headless);
    }

    #[test]
    fn ui_handle_distinguishes_headless_from_noop_and_test_channels() {
        assert!(UiHandle::headless().is_headless());
        assert!(!UiHandle::noop().is_headless());
        let (tx, _rx) = mpsc::sync_channel(1);
        assert!(!UiHandle::from_channel(tx).is_headless());
        assert!(!UiHandle::from_callback(Arc::new(|_| {})).is_headless());
    }
}
