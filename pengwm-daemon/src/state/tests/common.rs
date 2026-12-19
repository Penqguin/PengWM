use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use super::super::StateManager;
use crate::adapter::DisplayInfo;
use crate::adapter_test::{TestAdapter, TestHandle};
use crate::config::keybinds::KeybindConfig;
use crate::config::Settings;
use crate::key_dispatch::{KeyDispatcher, PrefixConfig};
use crate::ui::UiHandle;

use pengwm_core::command::{BarMessage, BarState, PillCard};

pub(super) use crate::adapter_test::Fault;

pub(super) fn attach_bar_channel(sm: &mut StateManager) -> mpsc::Receiver<BarMessage> {
    let (tx, rx) = mpsc::sync_channel(64);
    sm.ui = UiHandle::from_channel(tx);
    rx
}

pub(super) fn clear_bar_messages(rx: &mpsc::Receiver<BarMessage>) {
    while rx.try_recv().is_ok() {}
}

pub(super) fn drain_pill_cards(rx: &mpsc::Receiver<BarMessage>) -> Option<Vec<PillCard>> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|msg| match msg {
            BarMessage::Pill { cards, .. } => Some(cards),
            _ => None,
        })
        .last()
}

pub(super) fn drain_bar_state(rx: &mpsc::Receiver<BarMessage>) -> Option<BarState> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|msg| match msg {
            BarMessage::State(state) => Some(state),
            _ => None,
        })
        .last()
}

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
    let (tx, _) = mpsc::sync_channel(64);
    let dispatcher = test_dispatcher();
    let adapter = make_adapter(display_count);
    let handle = TestHandle::new(adapter);
    let boxed: Box<dyn crate::adapter::OsAdapter> = Box::new(handle.shared());
    (
        StateManager::new(
            tx,
            Settings::default(),
            dispatcher,
            boxed,
            UiHandle::noop(),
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
    let (tx, _) = mpsc::sync_channel(64);
    let dispatcher = test_dispatcher();
    let mut adapter = TestAdapter::new();
    adapter.displays = displays;
    adapter.frontmost = std::cell::Cell::new(Some(42));
    adapter.running_apps.borrow_mut().push(42);
    let handle = TestHandle::new(adapter);
    let boxed: Box<dyn crate::adapter::OsAdapter> = Box::new(handle.shared());
    (
        StateManager::new(
            tx,
            Settings::default(),
            dispatcher,
            boxed,
            UiHandle::noop(),
            vec![],
        ),
        handle,
    )
}

/// Simulate a real passive pointer press + drag-start on `window_id` so tests
/// exercise the pointer-grounded drag interface without test-only bypasses.
pub(in crate::state) fn begin_pointer_drag(
    sm: &mut StateManager,
    handle: &TestHandle,
    window_id: pengwm_core::tree::WindowId,
    now: std::time::Instant,
) -> u64 {
    let signal = sm.pointer_drag_signal();
    signal.set_tap_available(true);
    let display_id = sm
        .find_workspace_of_any(window_id)
        .map(|idx| sm.workspaces[idx].monitor_id)
        .unwrap_or(1);
    let click_rect = handle
        .rect(window_id)
        .or_else(|| {
            sm.find_workspace_of_any(window_id).and_then(|idx| {
                sm.workspaces[idx]
                    .layout_tiled(sm.gap_inner, sm.gap_outer)
                    .get(&window_id)
                    .copied()
            })
        })
        .unwrap_or_else(|| pengwm_core::layout::Rect::new(10.0, 10.0, 100.0, 100.0));
    handle.set_click_target(crate::adapter::ClickTarget::Window {
        window_id,
        display_id,
    });
    let gen = signal.begin_press();
    sm.on_mouse_clicked_with_gen_at(click_rect.x + 10.0, click_rect.y + 10.0, gen, now);
    let dragged_gen = signal
        .mark_dragged()
        .expect("fresh press must transition Pressed -> Dragging");
    assert_eq!(dragged_gen, gen);
    sm.on_mouse_drag_started(gen);
    gen
}
