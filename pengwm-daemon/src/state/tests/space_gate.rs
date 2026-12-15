//! The native-Space gate (ADR-0007): while a display shows any user
//! desktop other than its first, the WM does not act on that display —
//! but a display on its first desktop stays fully managed.

use super::common::*;
use pengwm_core::command::Command;
use pengwm_core::tree::Direction;
use std::time::Duration;

#[test]
fn layout_writes_are_deferred_while_the_display_is_off_its_first_desktop() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);

    handle.set_first_desktop(1, false);
    sm.refresh_space_gate_for_test();
    assert!(!sm.display_may_act(1));

    handle.displace(100, 300.0, 200.0);
    let now = std::time::Instant::now() + Duration::from_secs(5);
    sm.on_window_moved_at(100, handle.rect(100).unwrap(), now);
    let writes = handle.writes();
    sm.apply_layout_at(sm.active_workspace_idx(), now);
    assert_eq!(
        handle.writes(),
        writes,
        "no OS write may land on a display showing a non-first desktop"
    );
}

#[test]
fn returning_to_the_first_desktop_resyncs_the_layout() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);

    handle.set_first_desktop(1, false);
    sm.refresh_space_gate_for_test();
    handle.displace(100, 300.0, 200.0);
    // Displacement invalidates the applied cache, so a resync must write.
    let now = std::time::Instant::now() + Duration::from_secs(5);
    sm.on_window_moved_at(100, handle.rect(100).unwrap(), now);
    let writes = handle.writes();
    sm.apply_layout_at(sm.active_workspace_idx(), now);
    assert_eq!(handle.writes(), writes);

    handle.set_first_desktop(1, true);
    sm.refresh_space_gate_for_test();
    assert!(sm.display_may_act(1));
    assert!(
        handle.writes() > writes,
        "the return resync must re-assert the visible workspace from the model"
    );
}

#[test]
fn commands_acting_on_a_gated_display_are_refused() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let focused = sm.workspaces[0].focused_window_id();

    handle.set_first_desktop(1, false);
    // `on_command` refreshes the gate itself: a keybind right after the
    // swipe must not act on the Space the user just left.
    sm.on_command(
        Command::Focus {
            direction: Direction::Left,
        },
        None,
    );
    sm.on_command(Command::CycleWindow { backward: false }, None);
    assert_eq!(
        sm.workspaces[0].focused_window_id(),
        focused,
        "focus and window cycling must leave model focus unchanged while gated"
    );
    assert_eq!(handle.last_focused(), None, "no OS focus call either");
}

#[test]
fn a_gated_display_does_not_freeze_its_neighbor() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    handle.set_first_desktop(2, false);
    sm.refresh_space_gate_for_test();

    handle.displace(100, 300.0, 200.0);
    let now = std::time::Instant::now() + Duration::from_secs(5);
    sm.on_window_moved_at(100, handle.rect(100).unwrap(), now);
    let writes = handle.writes();
    sm.apply_layout_at(0, now);
    assert!(
        handle.writes() > writes,
        "display 1 is on its first desktop and stays fully managed"
    );
}

#[test]
fn focus_and_switch_commands_gate_at_the_resolved_display() {
    let (mut sm, handle) = setup_with_handle(2);
    assert_eq!(sm.displays.active().get(&1), Some(&0));
    assert_eq!(sm.displays.active().get(&2), Some(&1));
    sm.on_window_created(100, 42);
    // Put a window on the second output's workspace while it is allowed.
    sm.on_command(Command::MoveWindowToWorkspace { id: 2 }, None);
    assert!(sm.workspaces[1].find_window(100).is_some());

    // Display 2 is off its first desktop: switches to its workspace and
    // focus-display calls aimed at it are refused.
    handle.set_first_desktop(2, false);
    sm.on_command(Command::Workspace { id: 2 }, None);
    assert_eq!(sm.displays.focused_output(), Some(1));
    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Right,
        },
        None,
    );
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Swap which display is gated: display 2 is back and focusable while
    // display 1 is now the one the WM leaves alone.
    handle.set_first_desktop(2, true);
    handle.set_first_desktop(1, false);
    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Right,
        },
        None,
    );
    assert_eq!(
        sm.displays.focused_output(),
        Some(2),
        "a first-desktop display remains focusable while another is gated"
    );
}

#[test]
fn deferred_hides_drain_when_the_display_returns() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    // Admission into a hidden workspace while the display is away: move
    // the model membership without touching the OS.
    sm.workspaces[0].remove_window(100);
    sm.workspaces[1].add_window(100, None);
    let before = handle.rect(100);

    handle.set_first_desktop(1, false);
    sm.refresh_space_gate_for_test();
    sm.hide_windows_for_workspace(1, &[100], std::time::Instant::now());
    assert_eq!(handle.rect(100), before, "no hide write while gated");

    handle.set_first_desktop(1, true);
    sm.refresh_space_gate_for_test();
    assert_ne!(
        handle.rect(100),
        before,
        "the deferred hide placement lands on return"
    );

    // Move the window away and re-refresh: the deferred entry has been
    // drained, so refreshing again does not re-hide it.
    handle.displace(100, 100.0, 100.0);
    let displaced = handle.rect(100);
    sm.refresh_space_gate_for_test();
    assert_eq!(
        handle.rect(100),
        displaced,
        "drained deferred hides must not repeat on subsequent refreshes"
    );
}

#[test]
fn reveal_stack_skips_a_gated_display() {
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_window_kind(300, crate::adapter::WindowClass::Untracked);
    sm.on_window_created(300, 42);
    handle.inject_rect(
        300,
        pengwm_core::layout::Rect::new(800.0, 400.0, 200.0, 100.0),
    );
    let raised = handle.raised().len();

    handle.set_first_desktop(1, false);
    sm.refresh_space_gate_for_test();
    sm.reveal_stack(Some(1));
    sm.reveal_stack(None);
    assert_eq!(
        handle.raised().len(),
        raised,
        "no re-stack may land on a gated display"
    );
}

#[test]
fn untrack_judgment_is_deferred_until_the_display_returns() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);

    handle.set_first_desktop(1, false);
    sm.refresh_space_gate_for_test();
    // The app answers its listing without the window, and the element no
    // longer answers (the fake drops the rect with the listing) — the
    // shape of a real close, but observed while the display is away.
    handle.unlist_window(42, 100);
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        sm.store.contains(100),
        "an off-first-desktop omission is not a death verdict"
    );

    handle.set_first_desktop(1, true);
    sm.refresh_space_gate_for_test();
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        !sm.store.contains(100),
        "the same evidence judges once the display is back on its first desktop"
    );
}

#[test]
fn detector_unavailable_fails_open_and_resyncs() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.set_first_desktop(1, false);
    sm.refresh_space_gate_for_test();
    assert!(!sm.display_may_act(1));

    handle.set_space_detector_unavailable();
    handle.displace(100, 300.0, 200.0);
    let now = std::time::Instant::now() + Duration::from_secs(5);
    sm.on_window_moved_at(100, handle.rect(100).unwrap(), now);
    let writes = handle.writes();
    sm.refresh_space_gate_for_test();
    assert!(sm.display_may_act(1), "unavailable detector fails open");
    assert!(
        handle.writes() > writes,
        "the cleared gate resyncs the display it was suppressing"
    );
}

#[test]
fn idle_desktop1_polls_space_gate_at_two_second_cadence() {
    let (mut sm, handle) = setup_with_handle(1);
    let t0 = std::time::Instant::now() + Duration::from_secs(10);
    sm.refresh_space_gate(t0, true);
    let base = handle.displays_on_first_desktop_calls();

    // 100 ms, 1 s, and 1999 ms later on Desktop 1: throttled.
    sm.on_tick_at(t0 + Duration::from_millis(100));
    sm.on_tick_at(t0 + Duration::from_secs(1));
    sm.on_tick_at(t0 + Duration::from_millis(1999));
    assert_eq!(handle.displays_on_first_desktop_calls(), base);

    // At 2 s, the idle poll fires.
    sm.on_tick_at(t0 + Duration::from_secs(2));
    assert_eq!(handle.displays_on_first_desktop_calls(), base + 1);
}

#[test]
fn entering_limbo_switches_immediately_to_100ms_polling() {
    let (mut sm, handle) = setup_with_handle(1);
    let t0 = std::time::Instant::now() + Duration::from_secs(10);
    sm.refresh_space_gate(t0, true);

    // Idle Desktop 1 stays at 2 s; when the 2 s poll sees Desktop 2, the gate
    // enters limbo and switches immediately to 100 ms polling.
    handle.set_first_desktop(1, false);
    let t_enter = t0 + Duration::from_secs(2);
    sm.on_tick_at(t_enter);
    assert!(!sm.display_may_act(1));
    let base = handle.displays_on_first_desktop_calls();

    sm.on_tick_at(t_enter + Duration::from_millis(50));
    assert_eq!(handle.displays_on_first_desktop_calls(), base);

    sm.on_tick_at(t_enter + Duration::from_millis(100));
    assert_eq!(handle.displays_on_first_desktop_calls(), base + 1);
}

#[test]
fn active_space_did_change_arms_100ms_polling_for_1s_then_reverts_to_2s() {
    let (mut sm, handle) = setup_with_handle(1);
    let t0 = std::time::Instant::now() + Duration::from_secs(10);
    sm.on_space_changed_at(t0);
    let after_notify = handle.displays_on_first_desktop_calls();

    // Within 1 s settle window: polls every 100 ms even on Desktop 1.
    for step in 1..=9 {
        let t = t0 + Duration::from_millis(step * 100);
        sm.on_tick_at(t);
        assert_eq!(
            handle.displays_on_first_desktop_calls(),
            after_notify + step as usize,
            "expected 100 ms poll at +{}ms during settle window",
            step * 100
        );
    }

    // At +1000 ms (settle window elapsed), last poll was at +900 ms: reverts to 2 s.
    let after_settle = handle.displays_on_first_desktop_calls();
    sm.on_tick_at(t0 + Duration::from_secs(1));
    sm.on_tick_at(t0 + Duration::from_millis(2899));
    assert_eq!(
        handle.displays_on_first_desktop_calls(),
        after_settle,
        "must revert to 2 s idle cadence once settle window expires"
    );

    sm.on_tick_at(t0 + Duration::from_millis(2900));
    assert_eq!(handle.displays_on_first_desktop_calls(), after_settle + 1);
}

#[test]
fn command_entry_forces_refresh_bypassing_two_second_throttle() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let focused = sm.workspaces[0].focused_window_id();

    let t0 = std::time::Instant::now() + Duration::from_secs(10);
    sm.refresh_space_gate(t0, true);
    let base = handle.displays_on_first_desktop_calls();

    // Well inside the 2 s idle throttle, a command forces a fresh poll and
    // sees the display switched to Desktop 2.
    handle.set_first_desktop(1, false);
    sm.on_command_at(
        Command::Focus {
            direction: Direction::Left,
        },
        None,
        t0 + Duration::from_millis(50),
    );
    assert_eq!(handle.displays_on_first_desktop_calls(), base + 1);
    assert!(!sm.display_may_act(1));
    assert_eq!(sm.workspaces[0].focused_window_id(), focused);
}

#[test]
fn space_limbo_on_display_2_cancels_display_2_drag_without_cancelling_display_1() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Right,
        },
        None,
    );
    handle.inject_window(42, 300);
    handle.inject_window(42, 400);
    sm.on_window_created(300, 42);
    sm.on_window_created(400, 42);
    let rect_400 = handle.rect(400).unwrap();

    // 1. Active drag on display 1 survives display 2 entering Space limbo.
    let t0 = std::time::Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.drag_window(), Some(100));

    handle.set_first_desktop(2, false);
    sm.refresh_space_gate_for_test();
    assert_eq!(
        sm.drag.drag_window(),
        Some(100),
        "Space limbo on display 2 must preserve active drag on display 1"
    );
    assert_eq!(sm.drag.overlap_target(), Some(200));

    sm.on_tick_at(t0 + Duration::from_secs(2));
    assert!(sm.drag.is_idle());
    assert_eq!(handle.rect(100), Some(rect_200));
    assert_eq!(handle.rect(200), Some(rect_100));

    // 2. Active drag on display 2 is cancelled when display 2 enters Space limbo.
    handle.set_first_desktop(2, true);
    sm.refresh_space_gate_for_test();
    let t1 = t0 + Duration::from_secs(3);
    begin_pointer_drag(&mut sm, &handle, 300, t1);
    handle.inject_rect(300, rect_400);
    sm.on_window_moved_at(300, rect_400, t1);
    assert_eq!(sm.drag.drag_window(), Some(300));

    handle.set_first_desktop(2, false);
    sm.refresh_space_gate_for_test();
    assert!(
        sm.drag.is_idle(),
        "Space limbo on display 2 must cancel active drag on display 2"
    );
}
