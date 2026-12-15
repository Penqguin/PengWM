use std::time::{Duration, Instant};

use super::common::*;
use crate::state::blackout::WakeState;

#[test]
fn system_woke_resyncs_and_retiles() {
    // Sleep invalidates AX refs + display geometry while `applied_rects`
    // still claims "already at target". Wake must drop the cache, discover
    // untracked windows via the normal created path, and rewrite.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let now = Instant::now();
    let writes_after_tile = handle.writes();
    // Identical layout skips before wake.
    sm.apply_layout_at(sm.active_workspace_idx(), now);
    assert_eq!(handle.writes(), writes_after_tile);
    // Window that appeared mid-sleep: OS knows it, store does not.
    handle.inject_window(42, 300);
    // Window moved mid-sleep: OS truth disagrees with the cleared cache, so
    // the read-before-write check can't skip it and a rewrite is forced.
    // (Without this, placed windows correctly skip and no write happens.)
    handle.displace(200, 200.0, 200.0);
    sm.on_system_woke_at(now);
    // The resync is deferred until AX answers; the tick drives it.
    sm.on_tick_at(now);
    assert!(
        sm.workspaces.iter().any(|ws| ws.find_window(300).is_some()),
        "wake must tile windows missed during sleep"
    );
    assert!(
        handle.writes() > writes_after_tile,
        "wake must force rewrite despite unchanged layout"
    );
}

#[test]
fn transient_resize_failure_stays_tracked_and_retries() {
    // Live resize: the OS rejects size writes with kAXErrorFailure while
    // the user holds the resize handle, then accepts them once it settles.
    // The window must stay tracked (not untracked like a gone window), the
    // repeat failure must be throttled, and the next layout after the
    // contention clears must succeed.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let mut now = Instant::now();
    handle.set_fault(
        100,
        Fault::Transient("kAXErrorFailure (live resize)".into()),
    );
    // Displace the OS-side rect so the read-before-write check can't skip:
    // the write must actually be attempted to observe the contention. (The
    // failed writes never update it, so one displacement covers all three
    // layouts below.)
    handle.displace(100, 500.0, 500.0);

    // Force a rewrite attempt (mirrors the displaced path).
    now += Duration::from_secs(5);
    sm.on_window_moved_at(100, handle.rect(100).unwrap(), now);
    sm.apply_layout_at(sm.active_workspace_idx(), now);
    assert!(
        sm.store.contains(100),
        "transient failure must not untrack the window"
    );
    assert!(
        sm.workspaces.iter().any(|ws| ws.find_window(100).is_some()),
        "transient failure must not drop the window from the tree"
    );
    assert!(
        sm.layout_writer.throttle_armed(100),
        "first failure should arm the log throttle"
    );

    // Immediate retry (the next layout while still contested): still tracked,
    // throttle entry unchanged (repeat logs at debug, no spam).
    now += Duration::from_secs(1);
    sm.on_window_moved_at(100, handle.rect(100).unwrap(), now);
    sm.apply_layout_at(sm.active_workspace_idx(), now);
    assert!(sm.store.contains(100));
    assert!(sm.layout_writer.throttle_armed(100));

    // Contention clears: the write lands and the throttle resets.
    handle.clear_fault(100);
    now += Duration::from_secs(1);
    sm.on_window_moved_at(100, handle.rect(100).unwrap(), now);
    sm.apply_layout_at(sm.active_workspace_idx(), now);
    assert!(
        !sm.layout_writer.throttle_armed(100),
        "success must clear the throttle so the next episode logs fresh"
    );
    assert!(sm.workspaces.iter().any(|ws| ws.find_window(100).is_some()));
}

#[test]
fn drift_failure_stays_tracked_and_retries_without_poisoning_cache() {
    // Login-time Firefox: first write drifts (not-yet-resizable) and must
    // NOT poison `applied_rects` — otherwise manual re-tile skips forever
    // and only a full quit + reopen (fresh WindowId) heals it.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    let mut now = Instant::now();
    handle.set_fault(100, Fault::Drift);
    // Displace the OS-side rect so the read-before-write check can't skip:
    // the write must actually be attempted to observe the drift. (Drift
    // failures never update the OS rect, so one displacement covers both
    // layouts below.)
    handle.displace(100, 500.0, 500.0);

    // Force a rewrite attempt (mirrors the displaced path).
    now += Duration::from_secs(5);
    sm.on_window_moved_at(100, handle.rect(100).unwrap(), now);
    sm.apply_layout_at(sm.active_workspace_idx(), now);
    assert!(sm.store.contains(100), "drift must not untrack the window");
    assert!(
        sm.workspaces.iter().any(|ws| ws.find_window(100).is_some()),
        "drift must not drop the window from the tree"
    );
    assert!(
        sm.layout_writer.throttle_armed(100),
        "drift should arm the log throttle as transient"
    );

    // Drift clears (Firefox becomes resizable): next layout lands.
    handle.clear_fault(100);
    now += Duration::from_secs(1);
    sm.on_window_moved_at(100, handle.rect(100).unwrap(), now);
    sm.apply_layout_at(sm.active_workspace_idx(), now);
    assert!(
        !sm.layout_writer.throttle_armed(100),
        "success must clear the throttle"
    );
    assert!(sm.workspaces.iter().any(|ws| ws.find_window(100).is_some()));
}

#[test]
fn wake_skips_windows_already_at_target() {
    // Post-wake full rewrite is the Firefox storm: `on_system_woke` clears
    // `applied_rects`, but windows that haven't moved must still skip via
    // the read-before-write check — no write, no reflow.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let now = Instant::now();
    let writes_after_tile = handle.writes();
    sm.on_system_woke_at(now);
    sm.on_tick_at(now);
    assert!(
        !sm.wake_resync_pending(),
        "AX answered, so the resync committed"
    );
    assert_eq!(
        handle.writes(),
        writes_after_tile,
        "wake must not rewrite windows already at target"
    );
    assert!(
        sm.workspaces.iter().any(|ws| ws.find_window(100).is_some()),
        "skipped window stays tiled"
    );
    assert!(
        sm.workspaces.iter().any(|ws| ws.find_window(200).is_some()),
        "skipped window stays tiled"
    );
}

#[test]
fn misplaced_sweep_retiles_tracked_window_without_new_id() {
    // Tracked-but-misplaced: OS rect disagrees with target (drifted login
    // window). The 2s sweep must invalidate `applied_rects` and rewrite —
    // no fresh WindowId required.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    let writes_after_tile = handle.writes();
    // Externally displace the OS rect far from target, past grace and sweep interval.
    let now = Instant::now() + Duration::from_secs(5);
    handle.displace(100, 200.0, 200.0);
    sm.on_tick_at(now);
    assert!(
        handle.writes() > writes_after_tile,
        "misplaced sweep must force a rewrite"
    );
}

#[test]
fn pin_backoff_survives_the_misplaced_sweep() {
    // The post-wake Firefox storm. An app that refuses every write reports
    // Pinned each time, and `reconcile_misplaced_windows` runs every 2s —
    // a pinned window always reads as displaced, so the sweep invalidates
    // it on every tick. If `invalidate` also cleared the strike count, the
    // counter reset to 1 forever: PIN_STRIKES was unreachable, the backoff
    // never engaged, and Firefox took a full 3-attempt rewrite (~15 AX
    // round trips, each a reflow) every 2 seconds indefinitely.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let tiled = handle.rect(100).expect("initial tile rect");
    handle.set_fault(100, Fault::Pinned);
    handle.displace(100, 500.0, 500.0);

    // Advance past DISPLACE_GRACE and sweep every 2 seconds.
    let mut now = Instant::now() + Duration::from_secs(5);
    let mut per_sweep = Vec::new();
    for _ in 0..6 {
        let before = handle.writes();
        sm.on_tick_at(now);
        per_sweep.push(handle.writes() - before);
        now += Duration::from_secs(2);
    }
    assert_eq!(
        per_sweep,
        vec![1, 1, 1, 0, 0, 0],
        "backoff must engage after PIN_STRIKES and hold through the sweep"
    );
    // Backoff is a write throttle, not an untrack: the window stays owned
    // and stays tiled, and the workspace keeps its other window placed.
    assert!(sm.store.contains(100));
    assert!(sm.workspaces.iter().any(|ws| ws.find_window(100).is_some()));
    assert!(sm.workspaces.iter().any(|ws| ws.find_window(200).is_some()));

    // Time-bounded, never permanent: when the timer expires the sweep
    // retries exactly once, then goes quiet again for another backoff.
    now += Duration::from_secs(16);
    let before = handle.writes();
    sm.on_tick_at(now);
    assert_eq!(handle.writes() - before, 1, "expired backoff retries once");
    now += Duration::from_secs(2);
    let before = handle.writes();
    sm.on_tick_at(now);
    assert_eq!(
        handle.writes() - before,
        0,
        "and re-arms rather than storming"
    );

    // The app finally accepts writes: the pin heals and the window lands.
    handle.clear_fault(100);
    now += Duration::from_secs(16);
    sm.on_tick_at(now);
    assert_eq!(handle.rect(100), Some(tiled), "healed write lands");

    // Observable proof that the landed write cleared the pin: displacing
    // past DISPLACE_GRACE re-asserts immediately instead of being capped/backed off.
    handle.displace(100, 400.0, 0.0);
    now += Duration::from_secs(5);
    let before = handle.writes();
    sm.on_tick_at(now);
    assert_eq!(handle.writes() - before, 1, "a landed write clears the pin");
}

#[test]
fn wake_resync_waits_for_ax_instead_of_writing_through_stale_elements() {
    // The bug this exists for: `NSWorkspaceDidWake` arrives while AX is
    // still blacked out. Resyncing inline polled every app, got nothing
    // back (so the stale element refs survived), then wrote layouts
    // through those dead refs — every live window reported Gone and
    // started a 10s death timer. The resync must wait for AX instead.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let writes_after_tile = handle.writes();
    let mut now = Instant::now();

    handle.set_ax_blackout(true);
    sm.on_system_woke_at(now);
    assert!(
        sm.wake_resync_pending(),
        "wake arms the resync, it does not run it"
    );

    // Several ticks through the blackout: no writes, and crucially no
    // gone-grace timers started on windows that are very much alive.
    for _ in 0..4 {
        sm.on_tick_at(now);
        now += WakeState::PROBE_INTERVAL;
    }
    assert!(sm.wake_resync_pending(), "still waiting on AX");
    assert_eq!(
        handle.writes(),
        writes_after_tile,
        "must not write through stale elements during the blackout"
    );
    assert!(sm.store.contains(100) && sm.store.contains(200));
    assert!(sm.workspaces.iter().any(|ws| ws.find_window(100).is_some()));
    assert!(sm.workspaces.iter().any(|ws| ws.find_window(200).is_some()));

    // AX comes back, and a window appeared during sleep.
    handle.set_ax_blackout(false);
    handle.inject_window(42, 300);
    handle.displace(200, 300.0, 300.0);
    sm.on_tick_at(now);

    assert!(!sm.wake_resync_pending(), "resync commits once AX answers");
    assert!(
        sm.workspaces.iter().any(|ws| ws.find_window(300).is_some()),
        "the committed resync tiles windows missed during sleep"
    );
    assert!(
        handle.writes() > writes_after_tile,
        "the committed resync re-asserts displaced windows"
    );
}

#[test]
fn sweep_untrack_is_suppressed_while_wake_resync_pending() {
    // Same reason the resync itself waits on AX: during the blackout a
    // live app lists nothing, so the listing diff has no usable evidence
    // — acting on it would untrack the whole desktop. The pending untrack
    // resumes the moment AX answers: the committed resync untracks
    // windows that closed during sleep once the settle window passes.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.unlist_window(42, 100);
    handle.set_ax_blackout(true);
    let mut now = Instant::now();
    sm.on_system_woke_at(now);

    sm.on_tick_at(now);
    assert!(
        sm.wake_resync_pending(),
        "blackout keeps the resync waiting"
    );
    assert!(
        sm.store.contains(100),
        "the sweep must not untrack while the resync is pending"
    );

    // AX answers: the resync commits. The commit pass runs inside the
    // settle window it just opens — element reads can still be blacked
    // out right after wake — so it judges nothing. 100 is genuinely
    // dead (its writes fail Gone, as a dead window's do); the sweep
    // untracks it once the settle window passes.
    handle.set_fault(100, Fault::Gone);
    handle.set_ax_blackout(false);
    now += WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending(), "resync commits once AX answers");
    assert!(
        sm.store.contains(100),
        "the commit pass judges nothing inside its own settle window"
    );
    now += WakeState::WAKE_GONE_GRACE + Duration::from_millis(1);
    sm.on_tick_at(now);
    assert!(
        !sm.store.contains(100),
        "the sweep untracks the window that closed during sleep, post-settle"
    );
    assert!(sm.workspaces[0].find_window(100).is_none());
    assert!(
        sm.workspaces[0].find_window(200).is_some(),
        "the surviving sibling keeps its tile"
    );
}

#[test]
fn wake_resync_commits_at_the_deadline_even_if_ax_never_answers() {
    // A probe that can never succeed (genuinely windowless desktop, or an
    // AX subsystem that stays wedged) must not leave the resync armed
    // forever — the deadline forces it through exactly once.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.set_ax_blackout(true);
    let mut now = Instant::now();
    sm.on_system_woke_at(now);

    sm.on_tick_at(now);
    assert!(sm.wake_resync_pending(), "not yet at the deadline");

    now += WakeState::DEADLINE;
    sm.on_tick_at(now);
    assert!(
        !sm.wake_resync_pending(),
        "deadline commits the resync and disarms it"
    );
}

#[test]
fn double_wake_notification_arms_once() {
    // macOS fires both NSWorkspaceDidWake and ScreensDidWake for one wake.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.set_ax_blackout(true);
    let now = Instant::now();
    sm.on_system_woke_at(now);
    sm.on_system_woke_at(now + Duration::from_millis(10));
    assert!(sm.wake_resync_pending());
    // One commit clears it; the duplicate did not queue a second resync.
    handle.set_ax_blackout(false);
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());
}

#[test]
fn wake_settle_sweep_cannot_untrack_a_hidden_workspace_member() {
    // The user's repro: a window moved to a hidden workspace (DrRacket →
    // "notes"), then sleep. Only *listed* windows get their element refs
    // re-polled at the wake resync, so the hidden member's ref goes
    // stale; and macOS omits off-Space windows from `kAXWindows`. Once
    // the settle window passes, the listing diff's element probe
    // therefore misreads the live window as dead and untracks it — and
    // rediscovery re-homes it onto the active workspace. Tree membership
    // is the evidence a hidden member is alive: the sweep must not
    // judge it at all; its death verdict defers to reveal time.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.move_focused_to_workspace(1);
    assert!(
        sm.workspaces[1].find_window(100).is_some(),
        "precondition: the window lives on the hidden workspace"
    );

    // Sleep → wake. The app now omits the window (off-Space) and its
    // stale element ref reads as absent — the misjudgment shape.
    handle.unlist_window(42, 100);
    let mut now = Instant::now();
    sm.on_system_woke_at(now);
    sm.on_tick_at(now);
    assert!(
        !sm.wake_resync_pending(),
        "precondition: the resync committed (pid 42 still lists window 200)"
    );

    // The settle window passes; the sweep re-judges. The old behavior
    // untracked the live window here.
    now += WakeState::WAKE_GONE_GRACE + Duration::from_millis(1);
    sm.on_tick_at(now);
    assert!(
        sm.store.contains(100),
        "a hidden-workspace member must not be untracked by the listing diff"
    );
    assert!(
        sm.workspaces[1].find_window(100).is_some(),
        "the window must stay on its own workspace, not the active one"
    );
    assert!(
        sm.workspaces[0].find_window(100).is_none(),
        "the active workspace must not gain the window"
    );
}

#[test]
fn rediscovered_window_returns_to_its_last_workspace() {
    // The seatbelt: a window the store *does* lose (a minimized window
    // parked out of the tree is not shielded by membership; unlisted +
    // unreadable element = untracked) must return to its last workspace
    // at rediscovery, not fall through to the active-workspace fallback.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.move_focused_to_workspace(1);
    assert!(sm.workspaces[1].find_window(100).is_some());

    // Minimize: parked — out of the tree, still tracked.
    sm.on_window_hidden(100);
    assert!(sm.workspaces[1].find_window(100).is_none());
    assert!(sm.store.contains(100));

    // The misjudgment shape: unlisted, element read fails.
    handle.unlist_window(42, 100);
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        !sm.store.contains(100),
        "precondition: the sweep untracked the parked window"
    );

    // Rediscovery: the window reappears in its app's listing.
    handle.inject_window(42, 100);
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        sm.workspaces[1].find_window(100).is_some(),
        "the rediscovered window must return to its last workspace"
    );
    assert!(
        sm.workspaces[0].find_window(100).is_none(),
        "the active workspace must not gain the window"
    );
}

#[test]
fn hidden_reconcile_sits_out_the_blackout() {
    // The worst blackout artifact this gate covers: with every attribute
    // read unusable, the hidden-state reconcile's batched verdict reads
    // "not hidden" for everything — so every Hide-parked window would
    // mass-reveal (consume its park, re-tile through dead elements)
    // exactly as the machine wakes. The sweep sits out the blackout; the
    // resync's own commit pass re-tiles the visible set, and the first
    // post-commit sweep re-derives hidden state under healthy AX.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    // Minimize 200 through the event path — the OS keeps reporting it
    // hidden (the fake models both sides of a real minimize).
    handle.inject_hidden_window(200);
    sm.on_window_hidden(200);
    assert!(
        sm.store.is_hidden(200),
        "precondition: the window is Hide-parked"
    );

    let mut now = Instant::now();
    handle.set_ax_blackout(true);
    sm.on_system_woke_at(now);
    sm.store.force_reconcile_for_test();
    sm.on_tick_at(now);
    assert!(
        sm.wake_resync_pending(),
        "precondition: still in the blackout"
    );
    assert!(
        sm.store.is_hidden(200),
        "the blackout must not consume the park"
    );
    assert!(
        sm.workspaces[0].find_window(200).is_none(),
        "the blackout must not reveal the parked window"
    );

    // AX answers; the resync commits. The sweep now runs again — 200 is
    // genuinely still hidden, so it survives post-commit re-derivation.
    handle.set_ax_blackout(false);
    now += WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());
    assert!(sm.store.is_hidden(200), "still hidden, so still parked");
    assert!(sm.workspaces[0].find_window(200).is_none());

    // A false/unreadable hidden attribute during settle must not consume the
    // Hide park or park live siblings based on blackout evidence.
    handle.clear_hidden_window(200);
    handle.set_ax_blackout(true);
    sm.store.force_reconcile_for_test();
    now += Duration::from_secs(2);
    sm.on_tick_at(now);
    assert!(sm.store.is_hidden(200));
    assert!(sm.workspaces[0].find_window(200).is_none());
    assert!(sm.workspaces[0].find_window(100).is_some());
    handle.set_ax_blackout(false);

    // The user un-minimizes: the reveal happens through the sweep or the
    // event path the moment judgment is free.
    now += WakeState::WAKE_GONE_GRACE + Duration::from_millis(1);
    sm.on_tick_at(now);
    assert!(
        !sm.store.is_hidden(200),
        "post-blackout the sweep re-tiles the un-minimized window"
    );
    assert!(
        sm.workspaces[0].find_window(200).is_some(),
        "it returns to its remembered workspace"
    );
}

#[test]
fn misplaced_sweep_sits_out_the_blackout() {
    // Through the blackout, `applied_rects` still holds pre-sleep values
    // and every element read fails — the sweep would declare every
    // window unsettled and channel writes into dead elements (the churn
    // the resync defers by design). Suppressed: the commit pass clears
    // the cache and re-tiles every visible workspace itself.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let writes_after_tile = handle.writes();

    let mut now = Instant::now();
    handle.displace(100, 400.0, 0.0);
    handle.set_ax_blackout(true);
    sm.on_system_woke_at(now);
    now += Duration::from_secs(2);
    sm.on_tick_at(now);
    assert!(
        sm.wake_resync_pending(),
        "precondition: still in the blackout"
    );
    assert_eq!(
        handle.writes(),
        writes_after_tile,
        "the sweep must not fight the blackout over displaced windows"
    );

    // AX answers: the resync commits and re-asserts everything.
    handle.set_ax_blackout(false);
    now += WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());
    assert!(
        handle.writes() > writes_after_tile,
        "the committed resync re-asserts the displaced window"
    );
    assert!(
        handle.rect(100).is_some(),
        "the window's element is readable and placed again"
    );
}

#[test]
fn discovery_sweep_sits_out_the_blackout() {
    // A window born during sleep is discovered by the resync commit's own
    // poll — not by the tick sweep racing a partially answering AX,
    // where a first-call-wins routing verdict could be recorded from an
    // unreadable class read (a real popup frozen as a tiled sibling).
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    let mut now = Instant::now();
    handle.set_ax_blackout(true);
    handle.inject_window(42, 300);
    sm.on_system_woke_at(now);
    now += Duration::from_secs(2);
    sm.on_tick_at(now);
    assert!(
        sm.wake_resync_pending(),
        "precondition: still in the blackout"
    );
    assert!(
        !sm.store.contains(300),
        "the discovery sweep must not route mid-blackout"
    );

    handle.set_ax_blackout(false);
    now += WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());
    assert!(
        sm.workspaces.iter().any(|ws| ws.find_window(300).is_some()),
        "the committed resync itself tiles the window born during sleep"
    );
}

#[test]
fn focus_settle_sits_out_the_blackout() {
    // The settle drain's answer is an AX read; through the blackout it
    // reads None and the fallback ladder would commit `last_focused_window`
    // on blackout evidence. The drain stays armed (not consumed) and
    // commits OS truth on the first post-commit tick — the resync commit
    // itself re-reads `frontmost_pid`, so its inputs are healthy by then.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.set_frontmost(Some(42));
    handle.set_focused_window(42, Some(200));
    let mut now = Instant::now();
    sm.on_window_focused_event_at(200, now);

    // Past the settle quiet window, then sleep + wake: the drain is due
    // but its evidence is blacked out.
    now += Duration::from_millis(300);
    handle.set_ax_blackout(true);
    sm.on_system_woke_at(now);
    sm.on_tick_at(now);
    assert!(
        sm.wake_resync_pending(),
        "precondition: still in the blackout"
    );
    assert!(
        sm.focus_settle_dirty(),
        "the drain must stay armed across the blackout, not be consumed"
    );

    // AX answers: the resync commits, and the now-unlocked drain in the
    // same tick commits the OS truth.
    handle.set_ax_blackout(false);
    now += WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());
    assert!(
        !sm.focus_settle_dirty(),
        "the deferred settle commits right after the resync"
    );
    assert_eq!(
        sm.workspaces[0].focused_window_id(),
        Some(200),
        "OS truth lands once AX is healthy"
    );
}

#[test]
fn failed_wake_probes_do_not_replace_observers_and_ready_probe_commits_once() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.clear_observer_attach_calls();
    handle.clear_polled_pids();
    handle.clear_probed_pids();
    let mut now = Instant::now();
    handle.set_ax_blackout(true);
    sm.on_system_woke_at(now);
    sm.on_tick_at(now);
    assert_eq!(handle.probed_pids(), vec![42]);
    assert!(
        handle.polled_pids().is_empty(),
        "readiness probe must not run authoritative poll during blackout"
    );
    assert!(handle.observer_attach_calls().is_empty());
    assert!(sm.wake_resync_pending());

    handle.set_ax_blackout(false);
    now += WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert_eq!(handle.observer_attach_calls(), vec![42]);
    assert!(
        !handle.polled_pids().is_empty() && handle.polled_pids().iter().all(|&p| p == 42),
        "commit runs authoritative poll after observer replacement (and immediate tick sweep)"
    );
    assert!(!sm.wake_resync_pending());
}

#[test]
fn slow_wake_attach_and_poll_anchors_settle_after_poll_completion() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.inject_fullscreen_window(100);

    let t0 = Instant::now();
    sm.on_system_woke_at(t0);
    // Simulate observer attachment + authoritative polling stalling for 12 s
    // (> WAKE_GONE_GRACE). Settle must anchor at t0 + 12 s, not t0.
    let post_poll = t0 + Duration::from_secs(12);
    sm.on_tick_with_clock(t0, || post_poll);
    assert!(!sm.wake_resync_pending());

    // 5 s after poll completion (17 s after wake tick start): still in settle!
    assert!(
        !sm.may_judge_ax("post-slow-poll check", post_poll + Duration::from_secs(5)),
        "slow attach/poll must not consume the 10 s post-commit settle window"
    );
    assert!(!sm.try_park_fullscreen_at(100, post_poll + Duration::from_secs(5)));
    assert!(!sm.store.is_parked(100));

    // Once 10 s have elapsed AFTER post_poll, settle expires and deferred probe fires.
    sm.on_tick_at(post_poll + WakeState::WAKE_GONE_GRACE);
    assert!(sm.store.is_fullscreen_parked(100));
}

#[test]
fn settling_preserves_slow_waking_window_tile_order_until_element_recovers() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let ws_idx = sm.active_workspace_idx();
    let expected = sm.workspaces[ws_idx].layout_tiled(sm.gap_inner, sm.gap_outer);
    assert!(expected[&100].x < expected[&200].x);

    // Displace window 100 and inject `Fault::Gone` BEFORE wake commit so the
    // commit layout and subsequent settle-window layouts actually attempt
    // writes and genuinely exercise `Gone` + `gone_grace_at(now)`.
    handle.displace(100, 500.0, 500.0);
    handle.set_fault(100, Fault::Gone);

    let mut now = Instant::now();
    let writes_before_wake = handle.writes();
    sm.on_system_woke_at(now);
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());
    assert!(
        handle.writes() > writes_before_wake,
        "commit layout must attempt writing the displaced Gone window"
    );

    let mut prev_writes = handle.writes();
    for step_secs in [2, 3] {
        now += Duration::from_secs(step_secs);
        sm.apply_layout_at(ws_idx, now);
        assert!(
            handle.writes() > prev_writes,
            "uncached Gone window must be retried on settle layout pass"
        );
        prev_writes = handle.writes();
        assert!(
            sm.store.contains(100),
            "slow AX window must remain tracked during Wake settle"
        );
        assert!(sm.workspaces[ws_idx].find_window(100).is_some());
        assert!(sm.workspaces[ws_idx].find_window(200).is_some());
        assert_eq!(handle.rect(200), Some(expected[&200]));
    }

    handle.clear_fault(100);
    now += Duration::from_secs(2);
    sm.apply_layout_at(ws_idx, now);
    assert!(sm.workspaces[ws_idx].find_window(100).is_some());
    assert!(sm.workspaces[ws_idx].find_window(200).is_some());
    assert_eq!(handle.rect(100), Some(expected[&100]));
    assert_eq!(handle.rect(200), Some(expected[&200]));
}

#[test]
fn deferred_fullscreen_probe_survives_overlapping_second_wake() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    let mut now = Instant::now();

    // First wake commits and enters Settling; fullscreen probe is deferred.
    sm.on_system_woke_at(now);
    sm.on_tick_at(now);
    handle.inject_fullscreen_window(100);
    assert!(!sm.try_park_fullscreen_at(100, now));
    assert!(!sm.store.is_parked(100));

    // A second wake arrives during Settling before the deferred probe drained.
    now += Duration::from_secs(2);
    sm.on_system_woke_at(now);
    assert!(sm.wake_resync_pending());
    now += WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());
    assert!(
        !sm.store.is_parked(100),
        "deferred fullscreen probe stays queued during second wake's settle"
    );

    // Once the second wake's settle expires, the preserved probe parks 100.
    now += WakeState::WAKE_GONE_GRACE;
    sm.on_tick_at(now);
    assert!(
        sm.store.is_fullscreen_parked(100),
        "deferred fullscreen probe must survive an overlapping second wake"
    );
}

#[test]
fn fullscreen_probe_suppressed_during_settle_is_retried_after_settle() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    let mut now = Instant::now();
    sm.on_system_woke_at(now);
    sm.on_tick_at(now);
    handle.inject_fullscreen_window(100);

    assert!(!sm.try_park_fullscreen_at(100, now));
    assert!(!sm.store.is_parked(100));

    now += WakeState::WAKE_GONE_GRACE;
    sm.on_tick_at(now);
    assert!(sm.store.is_fullscreen_parked(100));
}

#[test]
fn fullscreen_park_is_not_revealed_by_false_ax_during_settle() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.inject_fullscreen_window(100);
    assert!(sm.try_park_fullscreen(100));
    assert!(sm.store.is_fullscreen_parked(100));

    let mut now = Instant::now();
    sm.on_system_woke_at(now);
    sm.on_tick_at(now);
    assert!(sm.store.is_fullscreen_parked(100));
    handle.clear_fullscreen_window(100);
    sm.store.force_reconcile_for_test();
    now += Duration::from_secs(2);
    sm.on_tick_at(now);
    assert!(sm.store.is_fullscreen_parked(100));
    assert!(sm.workspaces[0].find_window(100).is_none());

    now += WakeState::WAKE_GONE_GRACE;
    sm.on_tick_at(now);
    assert!(!sm.store.is_fullscreen_parked(100));
    assert!(sm.workspaces[0].find_window(100).is_some());
}

#[test]
fn wake_during_settle_rearms_blackout_and_extends_protection() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    let mut now = Instant::now();
    sm.on_system_woke_at(now);
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());

    now += Duration::from_secs(1);
    sm.on_system_woke_at(now);
    assert!(sm.wake_resync_pending());
    handle.set_ax_blackout(true);
    now += WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert!(sm.wake_resync_pending());
    assert!(sm.store.contains(100));
}

#[test]
fn wake_window_moved_without_pointer_drag_never_arms_or_swaps_across_all_phases() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    sm.pointer_drag_signal().set_tap_available(true);

    let ws_idx = sm.active_workspace_idx();
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();
    assert!(rect_100.x < rect_200.x);

    // 1. AX blackout phase: WindowMoved without pointer drag must not arm or swap.
    let mut now = Instant::now() + Duration::from_secs(1);
    handle.set_ax_blackout(true);
    sm.on_system_woke_at(now);
    let writes_at_wake = handle.writes();
    now += Duration::from_secs(1);
    sm.on_window_moved_at(100, rect_200, now);
    assert!(sm.drag.is_idle());
    now += Duration::from_secs(3);
    sm.on_tick_at(now);
    assert!(sm.drag.is_idle());
    assert_eq!(handle.writes(), writes_at_wake);
    assert_eq!(
        sm.workspaces[ws_idx].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100
    );
    assert_eq!(
        sm.workspaces[ws_idx].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
        rect_200
    );

    // 2. Wake settle phase: resync commits, still inside WAKE_GONE_GRACE.
    handle.set_ax_blackout(false);
    now += WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending());
    assert!(!sm.may_judge_ax("test check", now));

    let writes_after_commit = handle.writes();
    sm.on_window_moved_at(100, rect_200, now + Duration::from_millis(100));
    assert!(sm.drag.is_idle());
    // Tick before 2 s sweep: no blackout SnapBack write, no swap.
    sm.on_tick_at(now + Duration::from_millis(700));
    assert_eq!(handle.writes(), writes_after_commit);
    assert_eq!(
        sm.workspaces[ws_idx].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100
    );
    assert_eq!(
        sm.workspaces[ws_idx].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
        rect_200
    );
    // Tick past 2 s hold inside settle: still never swaps.
    sm.on_tick_at(now + Duration::from_secs(3));
    assert!(sm.drag.is_idle());
    assert_eq!(handle.rect(100), Some(rect_100));
    assert_eq!(handle.rect(200), Some(rect_200));

    // 3. Normal phase (past settle & DISPLACE_GRACE): WindowMoved without pointer
    // drag still never arms drag or swaps [A, B] into [B, A].
    now += WakeState::WAKE_GONE_GRACE + Duration::from_secs(2);
    assert!(sm.may_judge_ax("test check", now));
    sm.on_window_moved_at(100, rect_200, now);
    assert!(sm.drag.is_idle());
    sm.on_tick_at(now + Duration::from_secs(3));
    assert!(sm.drag.is_idle());
    assert_eq!(handle.rect(100), Some(rect_100));
    assert_eq!(handle.rect(200), Some(rect_200));
}

#[test]
fn active_drag_at_system_woke_is_cancelled_immediately_and_never_swaps() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let ws_idx = sm.active_workspace_idx();
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    let mut now = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, now);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, now);
    assert!(!sm.drag.is_idle());
    assert_eq!(sm.drag.overlap_target(), Some(200));

    now += Duration::from_millis(500);
    sm.on_system_woke_at(now);
    assert!(
        sm.drag.is_idle(),
        "SystemWoke must cancel an active drag immediately"
    );

    // Resync commits and 2 s+ pass: [100, 200] never swaps.
    sm.on_tick_at(now);
    now += Duration::from_secs(3);
    sm.on_tick_at(now);
    assert!(sm.drag.is_idle());
    assert_eq!(handle.rect(100), Some(rect_100));
    assert_eq!(handle.rect(200), Some(rect_200));
    assert_eq!(
        sm.workspaces[ws_idx].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100
    );
    assert_eq!(
        sm.workspaces[ws_idx].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
        rect_200
    );
}
