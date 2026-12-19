//! The native-Space gate (ADR-0007): while a display is in Space limbo
//! (a non-first user desktop or native fullscreen Space), the WM does not
//! act on that display — while displays on Desktop 1 stay fully managed.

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

#[test]
fn workspace_command_from_gated_display_refuses_hidden_with_locked_pill_and_jumps_to_managed() {
    use pengwm_core::command::BarMessage;

    // Single-monitor: workspace-2 (hidden) and workspace-1 (same gated workspace)
    // while display 1 is in Space limbo both refuse & flash a locked pill.
    let (mut sm1, handle1) = setup_with_handle(1);
    let rx1 = attach_bar_channel(&mut sm1);
    let t0 = std::time::Instant::now() + Duration::from_secs(10);
    handle1.set_first_desktop(1, false);
    sm1.refresh_space_gate(t0, true);
    clear_bar_messages(&rx1);

    sm1.on_command_at(Command::Workspace { id: 2 }, None, t0);
    assert_eq!(sm1.displays.active().get(&1), Some(&0));
    let cards1 = drain_pill_cards(&rx1)
        .expect("refused hidden workspace switch on gated display must flash locked pill");
    assert_eq!(cards1.len(), 1);
    assert_eq!(cards1[0].display_id, 1);
    assert!(cards1[0].locked);
    assert_eq!(cards1[0].label(), "1 · ws-1 · locked");

    // Pressing workspace-1 (target == current_idx) on the gated display also refuses
    // with a locked pill rather than flashing an unlocked workspace pill.
    sm1.on_command_at(Command::Workspace { id: 1 }, None, t0);
    let same_ws_cards = drain_pill_cards(&rx1)
        .expect("refused same-workspace switch on gated display must flash locked pill");
    assert_eq!(same_ws_cards.len(), 1);
    assert_eq!(same_ws_cards[0].display_id, 1);
    assert!(same_ws_cards[0].locked);

    // Steady-state Space-limbo tick poll must not emit PillRetain and wipe a flashing locked pill.
    sm1.on_tick_at(t0 + Duration::from_millis(150));
    assert!(
        !std::iter::from_fn(|| rx1.try_recv().ok())
            .any(|msg| matches!(msg, BarMessage::PillRetain { .. } | BarMessage::PillHide)),
        "steady-state limbo poll must not wipe a flashing locked pill"
    );

    // Non-workspace refused commands stay silent (no pill).
    sm1.on_command_at(
        Command::Focus {
            direction: Direction::Left,
        },
        None,
        t0 + Duration::from_millis(160),
    );
    sm1.on_command_at(Command::Close, None, t0 + Duration::from_millis(170));
    assert!(drain_pill_cards(&rx1).is_none());

    // Disabled locked_indicator or pill_enabled stays silent.
    sm1.locked_indicator = false;
    sm1.on_command_at(
        Command::Workspace { id: 2 },
        None,
        t0 + Duration::from_millis(180),
    );
    assert!(drain_pill_cards(&rx1).is_none());

    sm1.locked_indicator = true;
    sm1.pill_enabled = false;
    sm1.on_command_at(
        Command::Workspace { id: 2 },
        None,
        t0 + Duration::from_millis(190),
    );
    assert!(drain_pill_cards(&rx1).is_none());

    // Multi-monitor: display 1 gated (ws 0), display 2 managed (ws 1), focused_output = 1.
    let (mut sm2, handle2) = setup_with_handle(2);
    handle2.inject_window(42, 300);
    sm2.workspaces[1].add_window(300, None);
    sm2.store.register(300, 42);
    let rx2 = attach_bar_channel(&mut sm2);

    handle2.set_first_desktop(1, false);
    sm2.refresh_space_gate_for_test();
    clear_bar_messages(&rx2);

    // Pressing workspace-3 (hidden) while focused on gated display 1 refuses and flashes locked pill on 1.
    sm2.on_command(Command::Workspace { id: 3 }, None);
    assert_eq!(sm2.displays.focused_output(), Some(1));
    assert_eq!(sm2.displays.active().get(&1), Some(&0));
    let cards2 = drain_pill_cards(&rx2)
        .expect("refused hidden switch from gated display must flash locked pill");
    assert_eq!(cards2[0].display_id, 1);
    assert!(cards2[0].locked);

    // Pressing workspace-2 (visible on managed display 2) from gated display 1 jumps focus-only to display 2
    // and flashes only display 2 (no pill on gated display 1).
    sm2.on_command(Command::Workspace { id: 2 }, None);
    assert_eq!(sm2.displays.focused_output(), Some(2));
    assert_eq!(sm2.displays.active().get(&1), Some(&0));
    assert_eq!(sm2.displays.active().get(&2), Some(&1));
    let jump_cards =
        drain_pill_cards(&rx2).expect("jump to managed display should flash managed display pill");
    assert_eq!(jump_cards.len(), 1);
    assert_eq!(jump_cards[0].display_id, 2);
    assert!(!jump_cards[0].locked);

    // Pressing workspace-1 (visible on gated display 1) from managed display 2 refuses and flashes locked pill on 1.
    sm2.on_command(Command::Workspace { id: 1 }, None);
    assert_eq!(sm2.displays.focused_output(), Some(2));
    let locked_target_cards = drain_pill_cards(&rx2)
        .expect("refused switch to gated display's workspace must flash locked pill on display 1");
    assert_eq!(locked_target_cards.len(), 1);
    assert_eq!(locked_target_cards[0].display_id, 1);
    assert!(locked_target_cards[0].locked);
}

#[test]
fn managed_display_can_pull_and_move_into_hidden_workspace_with_stale_limbo_monitor_id() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);

    // Workspace 2 (id 3, index 2) is hidden, with stale monitor_id = 2 (the display about to go into limbo).
    sm.workspaces[2].reseat(2, (1920, 0), (1920, 1080));
    assert!(!sm.displays.is_visible(2, &sm.workspaces));
    assert_eq!(sm.workspaces[2].monitor_id, 2);

    // Display 2 enters Space limbo while display 1 remains managed.
    handle.set_first_desktop(2, false);
    sm.refresh_space_gate_for_test();
    assert!(!sm.display_may_act(2));
    assert!(sm.display_may_act(1));

    // Seed an existing deferred hide on hidden workspace 3 (while its monitor_id is limbo 2).
    handle.inject_window(42, 300);
    sm.workspaces[2].add_window(300, None);
    sm.store.register(300, 42);
    sm.hide_windows_for_workspace(2, &[300], std::time::Instant::now());
    assert!(sm.space_gate.has_deferred_hide(300));

    // Moving window 100 from display 1 into gated visible workspace 2 (index 1) is refused.
    sm.on_command(Command::MoveWindowToWorkspace { id: 2 }, None);
    assert!(sm.workspaces[0].find_window(100).is_some());
    assert!(sm.workspaces[1].find_window(100).is_none());

    // Moving window 100 from display 1 into hidden workspace 3 (index 2, stale monitor_id = 2) succeeds,
    // reseats workspace 3 onto display 1 (including origin & size), drains its stale deferred hide,
    // and hides 100 immediately (no deferred hide).
    sm.workspaces[0].focus_window(100);
    sm.on_command(Command::MoveWindowToWorkspace { id: 3 }, None);
    assert!(sm.workspaces[2].find_window(100).is_some());
    assert_eq!(sm.workspaces[2].monitor_id, 1);
    assert_eq!(
        sm.workspaces[2].monitor_origin(),
        sm.workspaces[0].monitor_origin()
    );
    assert_eq!(
        sm.workspaces[2].monitor_size(),
        sm.workspaces[0].monitor_size()
    );
    assert!(
        !sm.space_gate.has_deferred_hide(100),
        "reseated hidden destination must hide immediately without deferring"
    );
    assert!(
        !sm.space_gate.has_deferred_hide(300),
        "reseating hidden workspace onto a managed display must drain stale deferred hides"
    );

    // Also pull another hidden workspace (id 4, index 3) with stale monitor_id = 2 onto managed display 1.
    sm.workspaces[3].reseat(2, (1920, 0), (1920, 1080));
    sm.on_command(Command::Workspace { id: 4 }, None);
    assert_eq!(sm.displays.active().get(&1), Some(&3));
    assert_eq!(sm.workspaces[3].monitor_id, 1);
}

#[test]
fn three_monitor_directional_commands_skip_middle_gated_monitor() {
    use crate::adapter::DisplayInfo;

    let (mut sm, handle) = setup_with_display_layout(vec![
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
        DisplayInfo {
            id: 3,
            origin: (3840, 0),
            size: (1920, 1080),
        },
    ]);
    handle.inject_window(42, 100);
    sm.on_window_created(100, 42);
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Middle display 2 enters Space limbo.
    handle.set_first_desktop(2, false);
    sm.refresh_space_gate_for_test();

    // FocusDisplay Right from display 1 skips display 2 and lands on display 3.
    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Right,
        },
        None,
    );
    assert_eq!(sm.displays.focused_output(), Some(3));

    // FocusDisplay Left from display 3 skips display 2 and lands back on display 1.
    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Left,
        },
        None,
    );
    assert_eq!(sm.displays.focused_output(), Some(1));

    // MoveWindowToDisplay Right from display 1 skips display 2 and moves 100 onto display 3's workspace (index 2).
    sm.on_command(
        Command::MoveWindowToDisplay {
            direction: Direction::Right,
        },
        None,
    );
    assert!(sm.workspaces[2].find_window(100).is_some());
    assert!(sm.workspaces[1].find_window(100).is_none());

    // Leaving a gated display works: focused_output = 2 -> FocusDisplay Left lands on display 1.
    sm.displays.set_focused_output(2);
    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Left,
        },
        None,
    );
    assert_eq!(sm.displays.focused_output(), Some(1));
}

#[test]
fn bar_state_marks_gated_visible_workspaces_locked_and_hot_reloads() {
    use crate::config::keybinds::KeybindConfig;
    use crate::config::Settings;

    let (mut sm, handle) = setup_with_handle(2);
    let rx = attach_bar_channel(&mut sm);

    // Entering Space limbo immediately publishes BarState with locked = true on display 2.
    handle.set_first_desktop(2, false);
    sm.refresh_space_gate_for_test();
    let state = drain_bar_state(&rx).expect("entering Space limbo must publish BarState");
    assert!(!state.workspaces[0].locked);
    assert!(state.workspaces[1].active);
    assert!(state.workspaces[1].locked);
    assert!(!state.workspaces[2].locked);

    // Hot-reloading locked_indicator = false clears locked in published BarState.
    let settings_off = Settings {
        locked_indicator: false,
        ..Settings::default()
    };
    sm.apply_reloaded_config(settings_off, KeybindConfig::default());
    let state_off = drain_bar_state(&rx).expect("reload must publish BarState");
    assert!(!state_off.workspaces[1].locked);

    // Hot-reloading locked_indicator = true restores locked while display 2 stays gated,
    // and returning display 2 to Desktop 1 clears locked to false.
    sm.apply_reloaded_config(Settings::default(), KeybindConfig::default());
    let state_on = drain_bar_state(&rx).expect("reload must publish BarState");
    assert!(state_on.workspaces[1].locked);

    handle.set_first_desktop(2, true);
    sm.refresh_space_gate_for_test();
    let state_returned =
        drain_bar_state(&rx).expect("returning to Desktop 1 must publish BarState");
    assert!(!state_returned.workspaces[1].locked);
}

#[test]
fn escaping_gated_display_with_traveling_overlay_focuses_managed_destination_not_gated_overlay() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.displays.set_max_tiles(1);
    sm.on_window_created(100, 42);
    // Second window on display 1 becomes a Traveling pending overlay and takes focus.
    sm.on_window_created(200, 42);
    assert!(sm.workspaces[0].pending_window(200).is_some());
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(200));

    // Seed a managed window on display 2.
    handle.inject_window(42, 300);
    sm.workspaces[1].add_window(300, None);
    sm.workspaces[1].focus_window(300);
    sm.store.register(300, 42);

    // Display 1 enters Space limbo; jump to workspace 2 (visible on managed display 2).
    handle.set_first_desktop(1, false);
    sm.refresh_space_gate_for_test();
    sm.on_command(Command::Workspace { id: 2 }, None);

    assert_eq!(sm.displays.focused_output(), Some(2));
    assert!(
        sm.workspaces[0].pending_window(200).is_some(),
        "traveling overlay on gated display must stay put"
    );
    assert_eq!(
        handle.last_focused(),
        Some(300),
        "escaping Space limbo must focus display 2's window, never the uncarried gated overlay"
    );
}
