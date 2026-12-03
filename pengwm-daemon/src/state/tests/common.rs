use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

use super::super::StateManager;
use crate::adapter::DisplayInfo;
use crate::adapter_test::{TestAdapter, TestHandle};
use crate::bar_server::BarSender;
use crate::config::keybinds::KeybindConfig;
use crate::config::Settings;
use crate::key_dispatch::{KeyDispatcher, PrefixConfig};

pub(super) use crate::adapter_test::Fault;

pub(super) fn make_adapter(display_count: u32) -> TestAdapter {
    let mut adapter = TestAdapter::new();
    if display_count == 1 {
        adapter.displays = vec![DisplayInfo {
            id: 1,
            origin: (0, 0),
            size: (1920, 1080),
        }];
    }
    if display_count == 2 {
        adapter.displays = vec![
            DisplayInfo {
                id: 1,
                origin: (0, 0),
                size: (1920, 1080),
            },
            DisplayInfo {
                id: 2,
                origin: (1920, 0),
                size: (1920, 1080),
            },
        ];
    }
    adapter.frontmost = std::cell::Cell::new(Some(42));
    adapter.running_apps.borrow_mut().push(42);
    adapter
        .windows
        .borrow_mut()
        .entry(42)
        .or_default()
        .extend(vec![100, 200]);
    adapter.window_pids.borrow_mut().insert(100, 42);
    adapter.window_pids.borrow_mut().insert(200, 42);
    adapter
}

pub(super) fn test_dispatcher() -> Arc<Mutex<KeyDispatcher>> {
    Arc::new(Mutex::new(KeyDispatcher::new(
        KeybindConfig::default(),
        PrefixConfig::default(),
    )))
}

pub(super) fn setup(display_count: u32) -> StateManager {
    setup_with_handle(display_count).0
}

pub(in crate::state) fn setup_with_handle(display_count: u32) -> (StateManager, TestHandle) {
    let (tx, _) = mpsc::channel(64);
    let dispatcher = test_dispatcher();
    let adapter = make_adapter(display_count);
    let handle = TestHandle::new(adapter);
    let boxed: Box<dyn crate::adapter::OsAdapter> = Box::new(handle.shared());
    let (bar_tx, _) = mpsc::channel(64);
    (
        StateManager::new(
            tx,
            Settings::default(),
            dispatcher,
            boxed,
            BarSender::from_channel(bar_tx),
            vec![],
        ),
        handle,
    )
}

/// Same harness, but with an explicit display arrangement — tests that need
/// monitors where one is NOT the rightmost (e.g. a Sidecar to the left of
/// the built-in) can't be expressed by `make_adapter`'s 1/2-display presets.
pub(in crate::state) fn setup_with_display_layout(
    displays: Vec<DisplayInfo>,
) -> (StateManager, TestHandle) {
    let (tx, _) = mpsc::channel(64);
    let dispatcher = test_dispatcher();
    let mut adapter = TestAdapter::new();
    adapter.displays = displays;
    adapter.frontmost = std::cell::Cell::new(Some(42));
    adapter.running_apps.borrow_mut().push(42);
    let handle = TestHandle::new(adapter);
    let boxed: Box<dyn crate::adapter::OsAdapter> = Box::new(handle.shared());
    let (bar_tx, _) = mpsc::channel(64);
    (
        StateManager::new(
            tx,
            Settings::default(),
            dispatcher,
            boxed,
            BarSender::from_channel(bar_tx),
            vec![],
        ),
        handle,
    )
}
