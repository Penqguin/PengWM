//! Focus settling (docs/specs/0005-focus-timing.md): WM focus memory follows
//! the actually-focused window — click or keybind — via a settle re-read,
//! never last-arrival; with no OS focus it falls back to the last focused
//! window (visible member), otherwise the workspace seat stands. The
//! observed poisoning case: `126 → 30556 → 61` click-bounce with the
//! stale event arriving last.

use std::time::{Duration, Instant};

use super::common::{setup_with_display_layout, setup_with_handle};
use crate::adapter::{ClickTarget, DisplayInfo, WindowClass};
use pengwm_core::command::Command;
use pengwm_core::layout::Rect;
use pengwm_core::tree::Direction;

/// The poisoning case: three focused events inside the storm (the last
/// is the stale one), frontmost app's actual focus = 126. After settle,
/// the WM commits 126 — the OS truth — not last-arrival 61.
#[test]
fn click_bounce_commits_os_truth_not_last_arrival() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    // The OS's settled truth: frontmost pid 42's focused window is 200.
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(200));

    // The click storm: real (200), drift (100), stale (100 again) —
    // every one of them dispatch-marked.
    let now = Instant::now();
    sm.on_window_focused_event_at(200, now);
    sm.on_window_focused_event_at(100, now + Duration::from_millis(10));
    sm.on_window_focused_event_at(100, now + Duration::from_millis(20));
    sm.commit_settled_focus(now + Duration::from_millis(270));

    assert_eq!(
        sm.workspaces[0].focused_window_id(),
        Some(200),
        "WM focus memory must follow the OS's actually-focused window"
    );
}

/// No window in focus at commit time (desktop clicked / focus nowhere):
/// the last focused window takes over, if it is still a visible member —
/// NOT the storm's last stale arrival.
#[test]
fn no_os_focus_falls_back_to_last_focused_window() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);

    // Establish real focus THROUGH the storm channel (event-marked, so
    // the settle commits it and owns the last-focused memory).
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(200));
    let now = Instant::now();
    sm.on_window_focused_event_at(200, now);
    sm.commit_settled_focus(now + Duration::from_millis(250));

    // Now everything falls out of focus: no frontmost app, no window.
    handle.set_frontmost(None);
    // A stale focus event still arrives (the pre-settle 100 noise):
    sm.on_window_focused_event_at(100, now + Duration::from_millis(300));
    sm.commit_settled_focus(now + Duration::from_millis(550));

    assert_eq!(
        sm.workspaces[0].focused_window_id(),
        Some(200),
        "no OS focus → last focused window (200), never stale 100"
    );
}

/// Ladder (c): the last focused window's workspace went hidden — the
/// seat stands (no cross-workspace dragging, the i3 rule).
#[test]
fn hidden_last_focus_leaves_the_workspace_seat() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(200));
    let now = Instant::now();
    sm.on_window_focused_event_at(200, now);
    sm.commit_settled_focus(now + Duration::from_millis(250));

    // 200 moves to a hidden workspace (explicit command): its fallback
    // path must NOT drag it back into view after the settle.
    sm.on_command(
        pengwm_core::command::Command::MoveWindowToWorkspace { id: 2 },
        None,
    );
    handle.set_frontmost(None);
    sm.on_window_focused_event_at(100, now + Duration::from_millis(300));
    sm.commit_settled_focus(now + Duration::from_millis(550));

    // The i3 invariant: a hidden workspace's window never receives
    // focus — and nothing switched workspaces behind the user's back
    // (monitor 1 still shows workspace 1).
    assert_eq!(
        sm.displays.active().get(&1),
        Some(&0),
        "seat stands — no reverse-switch from the focus fallback"
    );
}

/// The settle gate: a tick inside the quiet window commits nothing new —
/// the drain is a no-op until 250 ms of quiet has passed (each storm
/// event re-arms it, and the immediate path already held the truth).
#[test]
fn unsettled_dirty_window_does_not_commit_early() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(200));
    let now = Instant::now();
    sm.on_window_focused_event_at(200, now);
    sm.commit_settled_focus(now + Duration::from_millis(250));

    // A fresh storm arrival: immediate path commits it (low-latency),
    // and 249ms later the drain must still leave it alone.
    sm.on_window_focused_event_at(100, now + Duration::from_millis(300));
    sm.commit_settled_focus(now + Duration::from_millis(549));
    assert_eq!(
        sm.workspaces[0].focused_window_id(),
        Some(100),
        "no settle yet → the drain stays out of the way"
    );

    // At exactly 250ms of quiet, OS truth replaces the stale observation.
    sm.commit_settled_focus(now + Duration::from_millis(550));
    assert_eq!(
        sm.workspaces[0].focused_window_id(),
        Some(200),
        "settled → OS truth commits"
    );
}

#[test]
fn command_reconciles_silent_cross_app_focus_before_move_window() {
    // Ghostty (pid 42, wid 100) -> Firefox (pid 77, wid 300) click-focus
    // without any notification, followed immediately by MoveWindow Left.
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_window(77, 300);
    sm.on_window_created(100, 42);
    sm.on_window_created(300, 77);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_window_focused(100);
    assert!(handle.rect(100).unwrap().x < handle.rect(300).unwrap().x);

    // User clicks Firefox (300) without any AX/NSWorkspace notification.
    handle.set_frontmost(Some(77));
    handle.set_focused_window(77, Some(300));

    sm.on_command(
        Command::MoveWindow {
            direction: Direction::Left,
        },
        None,
    );

    assert_eq!(sm.workspaces[0].focused_window_id(), Some(300));
    assert!(
        handle.rect(300).unwrap().x < handle.rect(100).unwrap().x,
        "MoveWindow must move Firefox (300), not Ghostty (100)"
    );
}

#[test]
fn command_during_click_bounce_storm_reconciles_to_live_os_focus() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(200));
    let t0 = Instant::now();
    sm.on_window_focused_event_at(200, t0);
    sm.commit_settled_focus(t0 + Duration::from_millis(250));
    assert!(handle.rect(100).unwrap().x < handle.rect(200).unwrap().x);

    // Click-bounce storm leaves stale 100 on the workspace within 250ms while
    // live OS focus is already settled on 200.
    sm.on_window_focused_event_at(100, Instant::now());
    assert!(sm.focus_settle_dirty());
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(100));

    sm.on_command(
        Command::MoveWindow {
            direction: Direction::Left,
        },
        None,
    );

    assert!(!sm.focus_settle_dirty());
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(200));
    assert!(
        handle.rect(200).unwrap().x < handle.rect(100).unwrap().x,
        "command must reconcile to live OS focus (200) before moving"
    );
}

#[test]
fn explicit_focus_display_onto_empty_output_survives_workspace_switch() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_window_focused(100);
    assert_eq!(sm.displays.focused_output(), Some(1));
    assert_eq!(sm.workspaces[1].window_count(), 0);

    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Right,
        },
        None,
    );
    assert_eq!(sm.displays.focused_output(), Some(2));

    // OS still reports window 100 focused on display 1; the unchanged OS focus
    // must not steal Workspace 3 back to display 1.
    sm.on_command(Command::Workspace { id: 3 }, None);
    assert_eq!(sm.displays.focused_output(), Some(2));
    assert_eq!(sm.displays.active().get(&2), Some(&2));
    assert_eq!(sm.displays.active().get(&1), Some(&0));
}

#[test]
fn app_activated_heals_observer_supersedes_switch_for_new_window_and_blocks_previous() {
    let (mut sm, handle) = setup_with_handle(2);
    handle.inject_window(77, 200);
    handle.inject_window(88, 300);
    sm.on_window_created(100, 42);
    sm.workspaces[1].add_window(200, None);
    sm.store.register(200, 77);
    sm.workspaces[0].add_window(300, None);
    sm.store.register(300, 88);
    sm.on_window_focused(100);
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Switch focus onto workspace 2 (visible on display 2). This arms 150ms
    // switch protection with `switch_previous_window = Some(100)`.
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_command(Command::Workspace { id: 2 }, None);
    assert_eq!(sm.displays.focused_output(), Some(2));

    // Late activation of pid 42 reporting the pre-switch window 100 stays blocked.
    let t = Instant::now();
    sm.on_app_activated_at(42, t);
    assert_eq!(sm.displays.focused_output(), Some(2));

    // Activation of pid 88 (no observer yet, window 300 != 100) heals the
    // observer, accepts 300, supersedes switch protection, and arms 250ms settle.
    assert!(!handle.observers().contains(&88));
    handle.set_focused_window(88, Some(300));
    sm.on_app_activated_at(88, t);
    assert!(handle.ensure_observer_calls().contains(&88));
    assert!(handle.observers().contains(&88));
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(300));
    assert_eq!(sm.displays.focused_output(), Some(1));
    assert!(sm.focus_settle_dirty());

    // Even when immediate focused_window_for_pid returns None, 250ms settle is armed.
    let (mut sm2, handle2) = setup_with_handle(1);
    sm2.on_window_created(100, 42);
    handle2.set_focused_window(42, None);
    sm2.on_app_activated_at(42, t);
    assert!(sm2.focus_settle_dirty());
}

#[test]
fn periodic_sweep_reconciles_silent_os_focus_drift_and_respects_wake_blackout() {
    let (mut sm, handle) = setup_with_handle(2);
    handle.inject_window(77, 200);
    sm.on_window_created(100, 42);
    sm.workspaces[1].add_window(200, None);
    sm.store.register(200, 77);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_window_focused(100);
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Silent OS focus drift to pid 77 / window 200 on display 2.
    handle.set_frontmost(Some(77));
    handle.set_focused_window(77, Some(200));

    // During wake blackout, periodic sweep must NOT reconcile.
    let mut now = Instant::now();
    handle.set_ax_blackout(true);
    sm.on_system_woke_at(now);
    sm.force_window_sweep_for_test();
    sm.on_tick_at(now);
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Commit wake resync cleanly while OS still points at 100, then drift to 200.
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    handle.set_ax_blackout(false);
    now += Duration::from_millis(600);
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Outside wake, silent OS drift reconciles on the 2s sweep.
    handle.set_frontmost(Some(77));
    handle.set_focused_window(77, Some(200));
    now += Duration::from_secs(3);
    sm.on_tick_at(now);
    assert_eq!(sm.displays.focused_output(), Some(2));
    assert_eq!(sm.workspaces[1].focused_window_id(), Some(200));
}

#[test]
fn untracked_and_popped_out_overlay_focus_updates_output_without_changing_tree_focus() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    sm.workspaces[1].add_window(200, None);
    sm.store.register(200, 42);

    // Untracked overlay 300 sitting on display 2.
    handle.inject_window(77, 300);
    handle.inject_window_kind(300, WindowClass::Untracked);
    handle.inject_rect(300, Rect::new(2000.0, 100.0, 400.0, 300.0));
    sm.on_window_created(300, 77);

    // Popped-out window 400 sitting on display 1.
    handle.inject_window(77, 400);
    sm.on_window_created(400, 77);
    handle.set_frontmost(Some(77));
    handle.set_focused_window(77, Some(400));
    sm.on_window_focused(400);
    sm.on_command(Command::TogglePopout, None);
    assert!(sm.store.is_popped_out(400));
    handle.inject_rect(400, Rect::new(100.0, 100.0, 400.0, 300.0));

    // Ensure workspace trees focus 100 (ws 0) and 200 (ws 1).
    sm.on_window_focused(200);
    sm.on_window_focused(100);
    assert_eq!(sm.displays.focused_output(), Some(1));

    sm.on_window_focused(300);
    assert_eq!(sm.displays.focused_output(), Some(2));
    assert_eq!(sm.workspaces[1].focused_window_id(), Some(200));

    sm.on_window_focused(400);
    assert_eq!(sm.displays.focused_output(), Some(1));
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(100));
}

#[test]
fn mouse_clicked_handles_desktop_window_hidden_parked_and_system_ui() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    sm.on_window_created(400, 42);
    sm.on_window_hidden(400);
    assert!(sm.store.is_parked(400));

    // Hidden workspace 2 (index 2) owns 300.
    sm.workspaces[2].add_window(300, None);
    sm.store.register(300, 42);
    sm.on_window_focused(100);
    assert_eq!(sm.displays.focused_output(), Some(1));

    let now = Instant::now();
    sm.protect_workspace_switch(now);

    // SystemUi click is ignored and preserves switch protection.
    handle.set_click_target(ClickTarget::SystemUi);
    sm.on_mouse_clicked_at(10.0, 10.0, now + Duration::from_millis(10));
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Hidden-workspace window click (bottom-edge strip) is ignored.
    handle.set_click_target(ClickTarget::Window {
        window_id: 300,
        display_id: 1,
    });
    sm.on_mouse_clicked_at(50.0, 1079.0, now + Duration::from_millis(20));
    assert_eq!(sm.displays.active().get(&1), Some(&0));

    // Parked window click is ignored.
    handle.set_click_target(ClickTarget::Window {
        window_id: 400,
        display_id: 1,
    });
    sm.on_mouse_clicked_at(50.0, 1079.0, now + Duration::from_millis(30));
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(100));

    // Desktop click on display 2 clears switch protection + dirty settle and targets display 2.
    sm.on_window_focused_event_at(100, now);
    assert!(sm.focus_settle_dirty());
    handle.set_click_target(ClickTarget::Desktop { display_id: 2 });
    sm.on_mouse_clicked_at(2200.0, 500.0, now + Duration::from_millis(40));
    assert_eq!(sm.displays.focused_output(), Some(2));
    assert!(!sm.focus_settle_dirty());

    // Visible window click on display 1 clears switch protection, focuses 100,
    // updates focused_output, and arms quiet settle.
    sm.protect_workspace_switch(now + Duration::from_millis(50));
    handle.set_click_target(ClickTarget::Window {
        window_id: 100,
        display_id: 1,
    });
    sm.on_mouse_clicked_at(200.0, 200.0, now + Duration::from_millis(60));
    assert_eq!(sm.displays.focused_output(), Some(1));
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(100));
    assert!(sm.focus_settle_dirty());
}

#[test]
fn command_reconciliation_unblocks_gated_display_before_space_gate_refusal() {
    let (mut sm, handle) = setup_with_handle(2);
    handle.inject_window(77, 200);
    handle.inject_window(77, 300);
    sm.on_window_created(100, 42);
    sm.workspaces[1].add_window(300, None);
    sm.workspaces[1].add_window(200, None);
    sm.store.register(300, 77);
    sm.store.register(200, 77);
    sm.apply_layout(1);
    assert!(handle.rect(300).unwrap().x < handle.rect(200).unwrap().x);

    // Display 1 enters a non-first native desktop while still focused_output = 1.
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_window_focused(100);
    handle.set_first_desktop(1, false);
    handle.set_first_desktop(2, true);
    sm.refresh_space_gate_for_test();
    assert!(!sm.display_may_act(1));
    assert!(sm.display_may_act(2));

    // User clicks window 200 on managed display 2 without any notification.
    handle.set_frontmost(Some(77));
    handle.set_focused_window(77, Some(200));

    // Command-time reconciliation runs before Space-gate refusal, switching
    // focused_output to display 2 so the move executes immediately.
    sm.on_command(
        Command::MoveWindow {
            direction: Direction::Left,
        },
        None,
    );

    assert_eq!(sm.displays.focused_output(), Some(2));
    assert!(
        handle.rect(200).unwrap().x < handle.rect(300).unwrap().x,
        "clicking onto managed display 2 must unblock the next command immediately"
    );
}

#[test]
fn click_window_followed_by_immediate_command_before_os_activates_does_not_revert_and_non_activating_cmd_click_settles(
) {
    // C1 part 1: click Firefox (300) while OS still reports Ghostty (100),
    // then run MoveWindow 10ms later -> must move Firefox (300), not revert to Ghostty (100).
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_window(77, 300);
    sm.on_window_created(100, 42);
    sm.on_window_created(300, 77);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_window_focused(100);
    sm.refresh_os_focus_baseline();
    assert!(handle.rect(100).unwrap().x < handle.rect(300).unwrap().x);

    let t0 = Instant::now();
    handle.set_click_target(ClickTarget::Window {
        window_id: 300,
        display_id: 1,
    });
    sm.on_mouse_clicked_at(600.0, 200.0, t0);
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(300));
    assert!(sm.focus_settle_dirty());

    // macOS has not finished activating Firefox yet (still reports Ghostty 100).
    sm.reconcile_os_focus_for_command(t0 + Duration::from_millis(10));
    sm.on_command(
        Command::MoveWindow {
            direction: Direction::Left,
        },
        None,
    );
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(300));
    assert!(
        handle.rect(300).unwrap().x < handle.rect(100).unwrap().x,
        "immediate MoveWindow after click must move Firefox (300), not revert to Ghostty (100)"
    );

    // C1 part 2: genuinely non-activating Cmd-click still settles back to OS truth (300) after 250ms.
    handle.set_frontmost(Some(77));
    handle.set_focused_window(77, Some(300));
    let t1 = t0 + Duration::from_millis(300);
    handle.set_click_target(ClickTarget::Window {
        window_id: 100,
        display_id: 1,
    });
    sm.on_mouse_clicked_at(600.0, 200.0, t1);
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(100));
    assert!(sm.focus_settle_dirty());
    sm.commit_settled_focus(t1 + Duration::from_millis(260));
    assert_eq!(
        sm.workspaces[0].focused_window_id(),
        Some(300),
        "genuinely non-activating Cmd-click must settle back to OS truth (300) after 250ms"
    );
}

#[test]
fn non_workspace_overlay_click_does_not_snap_back_on_command_or_settle() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    handle.inject_window(77, 900);
    handle.inject_window_kind(900, WindowClass::Untracked);
    handle.inject_rect(900, Rect::new(2000.0, 100.0, 300.0, 200.0));
    sm.on_window_created(900, 77);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_window_focused(100);
    sm.refresh_os_focus_baseline();
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Click non-activating Untracked overlay 900 on Display 2 while OS remains on 100.
    let t0 = Instant::now();
    handle.set_click_target(ClickTarget::Window {
        window_id: 900,
        display_id: 2,
    });
    sm.on_mouse_clicked_at(2100.0, 150.0, t0);
    assert_eq!(sm.displays.focused_output(), Some(2));
    assert!(!sm.focus_settle_dirty());

    sm.reconcile_os_focus_for_command(t0 + Duration::from_millis(10));
    assert_eq!(sm.displays.focused_output(), Some(2));

    sm.commit_settled_focus(t0 + Duration::from_millis(260));
    assert_eq!(sm.displays.focused_output(), Some(2));
}

#[test]
fn rapid_focus_then_command_with_deferred_os_activation_does_not_revert() {
    // C2: rapid Focus Right -> MoveWindow while OS `focus_window` has not reflected yet.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_window_focused(100);
    sm.refresh_os_focus_baseline();
    assert!(handle.rect(100).unwrap().x < handle.rect(200).unwrap().x);

    handle.set_defer_focus_window(true);
    sm.on_command(
        Command::Focus {
            direction: Direction::Right,
        },
        None,
    );
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(200));
    assert_eq!(handle.last_focused(), Some(200));
    // OS still reports 100!
    assert_eq!(handle.focused_pid_window(42), Some(100));

    // Rapid second command before macOS activates 200.
    sm.on_command(
        Command::MoveWindow {
            direction: Direction::Left,
        },
        None,
    );
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(200));
    assert!(
        handle.rect(200).unwrap().x < handle.rect(100).unwrap().x,
        "rapid MoveWindow must act on 200, not revert to stale OS window 100"
    );
}

#[test]
fn desktop_click_on_display_2_survives_finder_activation_and_settle() {
    // C3: clicking bare Desktop on Display 2 followed by Finder AppActivated
    // (both wid=None and Finder-window fallback) keeps focused_output on Display 2.
    for finder_wid in [None, Some(100)] {
        let (mut sm, handle) = setup_with_handle(2);
        let finder_pid = 500;
        handle.inject_bundle_id(finder_pid, "com.apple.finder".into());
        sm.on_window_created(100, 42);
        handle.set_frontmost(Some(42));
        handle.set_focused_window(42, Some(100));
        sm.on_window_focused(100);
        // Establish last_window = Some(100) via settle.
        let t0 = Instant::now();
        sm.on_window_focused_event_at(100, t0);
        sm.commit_settled_focus(t0 + Duration::from_millis(250));
        assert_eq!(sm.displays.focused_output(), Some(1));

        // Click bare Desktop on Display 2.
        let t_click = t0 + Duration::from_millis(300);
        handle.set_click_target(ClickTarget::Desktop { display_id: 2 });
        sm.on_mouse_clicked_at(2200.0, 500.0, t_click);
        assert_eq!(sm.displays.focused_output(), Some(2));
        assert!(!sm.focus_settle_dirty());

        // macOS activates Finder 20ms later.
        handle.set_frontmost(Some(finder_pid));
        handle.set_focused_window(finder_pid, finder_wid);
        sm.on_app_activated_at(finder_pid, t_click + Duration::from_millis(20));
        assert_eq!(sm.displays.focused_output(), Some(2));
        assert!(!sm.focus_settle_dirty());

        // Settle tick 300ms later must keep Display 2 focused.
        sm.commit_settled_focus(t_click + Duration::from_millis(350));
        assert_eq!(
            sm.displays.focused_output(),
            Some(2),
            "Finder activation (wid={finder_wid:?}) must not snap desktop click back to Display 1"
        );
    }
}

#[test]
fn workspace_switch_onto_empty_display_survives_late_pre_switch_event_and_settle() {
    // I3: Command::Workspace onto empty Display 2 followed by late pre-switch
    // notification and 270ms settle tick keeps focused_output on Display 2.
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_window_focused(100);
    sm.refresh_os_focus_baseline();
    assert_eq!(sm.displays.focused_output(), Some(1));
    assert_eq!(sm.workspaces[1].window_count(), 0);

    // Switch onto workspace 2 (empty on Display 2).
    sm.on_command(Command::Workspace { id: 2 }, None);
    assert_eq!(sm.displays.focused_output(), Some(2));
    assert!(!sm.focus_settle_dirty());

    // Late pre-switch notification from 100 arrives 20ms later and must not arm settle.
    let now = Instant::now();
    sm.on_window_focused_event_at(100, now + Duration::from_millis(20));
    assert_eq!(sm.displays.focused_output(), Some(2));
    assert!(!sm.focus_settle_dirty());

    // Settle tick 270ms later keeps Display 2 focused.
    sm.commit_settled_focus(now + Duration::from_millis(290));
    assert_eq!(sm.displays.focused_output(), Some(2));
}

#[test]
fn clicking_fullscreen_parked_window_focuses_its_display_while_hidden_parked_is_ignored() {
    // I4: clicking Fullscreen-parked window on Display 2 sets focused_output = 2,
    // while Hide-parked click is still ignored.
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    handle.inject_window(77, 200);
    sm.workspaces[1].add_window(200, None);
    sm.store.register(200, 77);
    handle.inject_fullscreen_window(200);
    assert!(sm.try_park_fullscreen(200));
    assert!(sm.store.is_fullscreen_parked(200));

    sm.on_window_created(300, 42);
    sm.on_window_hidden(300);
    assert!(sm.store.is_hidden(300));

    sm.on_window_focused(100);
    assert_eq!(sm.displays.focused_output(), Some(1));

    let now = Instant::now();
    // Hide-parked click is ignored.
    handle.set_click_target(ClickTarget::Window {
        window_id: 300,
        display_id: 2,
    });
    sm.on_mouse_clicked_at(2100.0, 1079.0, now);
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Fullscreen-parked click updates focused_output to Display 2 without arming settle.
    handle.set_click_target(ClickTarget::Window {
        window_id: 200,
        display_id: 2,
    });
    sm.on_mouse_clicked_at(2200.0, 200.0, now + Duration::from_millis(10));
    assert_eq!(sm.displays.focused_output(), Some(2));
    assert!(!sm.focus_settle_dirty());
}

#[test]
fn rapid_three_display_switch_blocks_late_notifications_from_both_prior_displays() {
    // M2: rapid D1 -> D2 -> D3 switch within 150ms blocks late focus events from both D1 and D2.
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
    handle.inject_window(42, 200);
    sm.workspaces[1].add_window(200, None);
    sm.store.register(200, 42);
    handle.inject_window(42, 300);
    sm.workspaces[2].add_window(300, None);
    sm.store.register(300, 42);

    sm.on_window_focused(100);
    let t0 = Instant::now();
    // D1 -> D2
    sm.displays.set_focused_output(2);
    sm.protect_workspace_switch_from(t0, Some(100));
    // D2 -> D3 30ms later
    sm.displays.set_focused_output(3);
    sm.protect_workspace_switch_from(t0 + Duration::from_millis(30), Some(200));

    // Late events from D1 (100) and D2 (200) stay blocked during switch protection.
    sm.on_window_focused_event_at(100, t0 + Duration::from_millis(60));
    assert_eq!(sm.displays.focused_output(), Some(3));
    sm.on_window_focused_event_at(200, t0 + Duration::from_millis(70));
    assert_eq!(sm.displays.focused_output(), Some(3));
}

#[test]
fn desktop_click_on_display_2_is_superseded_by_non_finder_app_activation() {
    let (mut sm, handle) = setup_with_handle(2);
    handle.inject_window(77, 300);
    sm.on_window_created(300, 77);
    sm.workspaces[1].add_window(200, None);
    sm.store.register(200, 42);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(200));
    sm.on_window_focused(200);
    assert_eq!(sm.displays.focused_output(), Some(2));

    // Click bare Desktop on Display 2 at t = 0.
    let t0 = Instant::now();
    handle.set_click_target(ClickTarget::Desktop { display_id: 2 });
    sm.on_mouse_clicked_at(2200.0, 500.0, t0);
    assert_eq!(sm.displays.focused_output(), Some(2));

    // At t + 100ms, a non-Finder app (pid 77, window 300 on Display 1) activates.
    handle.set_frontmost(Some(77));
    handle.set_focused_window(77, Some(300));
    sm.on_app_activated_at(77, t0 + Duration::from_millis(100));

    assert_eq!(sm.displays.focused_output(), Some(1));
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(300));
    assert!(sm.focus_settle_dirty());
}

#[test]
fn command_during_pending_transition_repairs_bounce_poisoned_focus() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(100));
    sm.on_window_focused(100);
    sm.refresh_os_focus_baseline();
    assert!(handle.rect(100).unwrap().x < handle.rect(200).unwrap().x);

    // Click window 200 on Display 1 at t = 0.
    let t0 = Instant::now();
    handle.set_click_target(ClickTarget::Window {
        window_id: 200,
        display_id: 1,
    });
    sm.on_mouse_clicked_at(1200.0, 200.0, t0);
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(200));

    // OS transitions to (42, 200); bounce delivers 200 then stale 100.
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(200));
    sm.on_window_focused_event_at(200, t0 + Duration::from_millis(5));
    sm.on_window_focused_event_at(100, t0 + Duration::from_millis(15));
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(100));
    assert!(sm.focus_settle_dirty());

    // At t + 25ms, command reconciliation repairs focus to 200 and clears dirty_since,
    // so MoveWindow Left moves 200 rather than stale 100.
    sm.reconcile_os_focus_for_command(t0 + Duration::from_millis(25));
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(200));
    assert!(!sm.focus_settle_dirty());

    sm.on_command(
        Command::MoveWindow {
            direction: Direction::Left,
        },
        None,
    );
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(200));
    assert!(
        handle.rect(200).unwrap().x < handle.rect(100).unwrap().x,
        "bounce-repaired MoveWindow must move 200, not stale 100"
    );
}

#[test]
fn cmd_tab_app_activation_on_fullscreen_parked_updates_focused_output_with_switch_guard() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    handle.inject_window(77, 200);
    sm.workspaces[1].add_window(200, None);
    sm.store.register(200, 77);
    handle.inject_fullscreen_window(200);
    assert!(sm.try_park_fullscreen(200));
    assert!(sm.store.is_fullscreen_parked(200));

    // Also keep a tiled sibling on display 2's Desktop-1 workspace so
    // `workspaces[1].focused_window_id()` differs from fullscreen-parked 200.
    handle.inject_window(42, 250);
    sm.workspaces[1].add_window(250, None);
    sm.workspaces[1].focus_window(250);
    sm.store.register(250, 42);

    // Also keep a hidden-parked window on display 2 to prove hidden parks remain ignored.
    handle.inject_window(88, 300);
    sm.workspaces[1].add_window(300, None);
    sm.store.register(300, 88);
    sm.on_window_hidden(300);
    assert!(sm.store.is_hidden(300));

    sm.on_window_focused(100);
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Cmd+Tab to pid 77 whose focused window 200 is fullscreen-parked on display 2.
    handle.inject_rect(200, Rect::new(1920.0, 0.0, 1920.0, 1080.0));
    handle.set_frontmost(Some(77));
    handle.set_focused_window(77, Some(200));
    let t0 = Instant::now();
    sm.on_app_activated_at(77, t0);
    assert_eq!(
        sm.displays.focused_output(),
        Some(2),
        "Cmd+Tab onto fullscreen-parked window must update focused_output to its display"
    );

    // Jump away to workspace 1 (on display 1) — arms 150 ms switch protection.
    handle.set_first_desktop(2, false);
    sm.on_command_at(Command::Workspace { id: 1 }, None, t0);
    assert_eq!(sm.displays.focused_output(), Some(1));

    // Late activation, focus, and command-time OS reconciliation from 200 within
    // 150 ms must all be suppressed (never snapping back to display 2).
    sm.on_app_activated_at(77, t0 + Duration::from_millis(50));
    sm.on_window_focused_event_at(200, t0 + Duration::from_millis(80));
    sm.reconcile_os_focus_for_command(t0 + Duration::from_millis(100));
    assert_eq!(
        sm.displays.focused_output(),
        Some(1),
        "switch protection must block late activation/focus/reconcile from fullscreen-parked window 200"
    );

    // After 150 ms switch protection expires, Cmd+Tab again tracks display 2 even via parked_idx fallback.
    handle.unlist_window(77, 200);
    handle.inject_window(77, 200); // window_rect is None -> falls back to parked_idx (ws 1 -> mon 2)
    handle.set_focused_window(77, Some(200));
    sm.on_app_activated_at(77, t0 + Duration::from_millis(200));
    assert_eq!(
        sm.displays.focused_output(),
        Some(2),
        "parked_idx fallback must resolve display 2 after switch protection expires"
    );

    // Direct window-focused event and command-time reconciliation also track display 2 once expired.
    sm.on_command_at(
        Command::Workspace { id: 1 },
        None,
        t0 + Duration::from_millis(250),
    );
    assert_eq!(sm.displays.focused_output(), Some(1));
    sm.on_window_focused_event_at(200, t0 + Duration::from_millis(450));
    assert_eq!(
        sm.displays.focused_output(),
        Some(2),
        "window focus event on fullscreen-parked window must update focused_output after switch protection"
    );

    // Hidden-parked window activation stays ignored and leaves focused_output untouched.
    sm.on_command_at(
        Command::Workspace { id: 1 },
        None,
        t0 + Duration::from_millis(500),
    );
    assert_eq!(sm.displays.focused_output(), Some(1));
    handle.set_frontmost(Some(88));
    handle.set_focused_window(88, Some(300));
    sm.on_app_activated_at(88, t0 + Duration::from_millis(700));
    assert_eq!(
        sm.displays.focused_output(),
        Some(1),
        "hidden-parked windows must remain ignored on app activation"
    );
}
