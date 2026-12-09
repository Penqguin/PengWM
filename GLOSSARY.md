# Glossary

Domain language for PengWM. Terms here name the seams and the concepts
behind them; code and docs should use these words exactly. Architecture
vocabulary (module, interface, seam, adapter, depth, leverage, locality)
comes from the design skill, not this file.

- **Focus observation** — A report of a focused window or app activation,
  received from a notification (`AXObserver`, `NSWorkspace`) or an OS read.
  An observation is evidence to evaluate, not a guarantee that the window is
  an eligible visible member.
- **Focus acceptance** — Applying an eligible focus observation to a
  Workspace's remembered window and, when switch protection permits,
  DisplaySet's focused output. Activation and delta-gated reconciliation
  supersede switch protection when OS focus moved to a different visible
  window; store-tracked Untracked overlays update focused output via their
  display without altering workspace focus. Acceptance never reveals a
  hidden workspace.
- **Focus reconciliation** — Delta-gated OS focus sync owned by
  `state::focus` at command entry and on the periodic sweep: reads live OS
  `(frontmost pid, focused window)` and runs focus acceptance only when OS
  focus actually changed (or quiet settling is armed), closing event-tap
  races and missed notifications while preserving explicit empty-output
  selections.
- **Click intent** — A passive, listen-only left mouse-down signal
  classified through `OsAdapter` into a window, desktop, or ignored system
  UI hit. Eligible window and desktop clicks clear switch protection and
  select their display; visible managed window clicks also update workspace
  focus immediately and arm quiet settling.
- **Settled focus memory** — The most recent window reported by a settled
  OS focus read. It may name a window that focus acceptance rejects; it
  supplies a fallback candidate only when a later read reports no focus.

- **Membership transition** — A window entering, leaving, or changing its
  Workspace membership, including admission, transfer, parking, return,
  and synchronous single-window or PID-wide retirement. Admission registers
  only managed windows after classification and rediscovery checks;
  retirement and parking clear `WindowStore`, `Workspace`, `LayoutWriter`,
  `SpaceGate`, `DragState`, `Placement seatbelt`, and `OsAdapter` state
  atomically without bouncing through the bounded event channel. A
  transition preserves or deliberately changes placement intent according
  to its cause; it does not reclassify the window's routing verdict.

- **Native-Space gate / Space limbo** — The per-display transition between
  the first user desktop, which PengWM manages, and later user desktops,
  where it preserves window membership but pauses management actions. Owned
  privately by `SpaceGate` in `state::space_gate` (limbo displays,
  deferred hides, two-tier poll throttle — 100 ms while in limbo or within
  the 1 s post-`ActiveSpaceDidChange` settle window, 2 s idle safety-net on
  Desktop 1 — plus immediate notification/command refresh and fail-open
  recovery), with all hide actuation executing through unified
  `hide_windows_for_workspace`.

- **Routing verdict** — The store's durable answer to "what is this window
  to me": `Tiled`, `Popup`, or `Untracked`. Recorded once at routing in
  `WindowStore` (`note_routed`, first-call-wins) so window identity
  survives the evictable element cache and its fallback
  re-classification. Ask the store, never re-derive from `window_kind`.
- **App identity** — The `pid → (bundle id, display name)` read behind
  routing, placement capture, and menubar labels. Owned inside
  `MacOsAdapter`'s unified per-PID resource table alongside each PID's
  app-level `AXUIElementRef`, behind one memoized ask at the `OsAdapter`
  seam (`app_identities` batched for a pass, `app_identity` for events):
  resolved identities cache positively (60 s TTL), unresolved/non-AppKit
  PIDs cache negatively (10 s TTL) and prune on miss resolution and
  dead-PID sweeps (`cached_pids` + `forget_pid`) without entering
  `observed_pids` (so identity-only PIDs are never polled for windows).
  Every consumer of identity — including menubar labels — asks this one
  seam directly.
- **Placement memory** — The session's durable "where did this window
  live" record: bundle + title → workspace **name** (per window,
  projected from the seatbelt at every save by `SessionPersistence` in
  `state::persistence`). Diagnostic data since ADR-0005: written to the
  session file but never consumed at routing — a new window routes by
  config, then the active workspace. Restore input only — membership
  stays single-sourced in the trees (ADR-0003).
- **Placement seatbelt** — The in-session, continuously maintained
  placement record (`state::persistence::SessionPersistence`,
  `note_where`/`rediscovery_hint`):
  window → (pid, workspace index, bundle, title, pending intent, order),
  noted at every placement change including park time via memoized
  `App identity`. Confirmed destroys remove the record immediately;
  unconfirmed untracks (listing-diff misjudgments or gone-grace) retain a
  capped stale entry (swept on app termination and dead-PID sweeps) so
  rediscovery can return the same window to its remembered home
  (`RediscoveryHint`). Projected into the session snapshot with explicit
  `Instant` throttling — restore input only, never a second membership
  owner (ADR-0003). A birth never re-homes to a remembered workspace, not
  even a re-created window's predecessor's home (ADR-0005 removed the
  successor ask).
- **Live recovery** — Same-boot, same-process restart recovery owned by
  `SessionPersistence` in `state::persistence` (`Session.live_windows`,
  ADR-0008). Restores verified tiled, overflow, and parked window homes
  and opening order on restart only when boot identity, process lifetime,
  WindowId/PID, and a unique readable `AXIdentifier` all match;
  unverifiable records fall back to fresh routing. Distinct from
  diagnostic **Placement memory**.
- **Hidden-member shield** — The listing diff never judges a window
  that is a member of a hidden workspace: macOS omits off-Space windows
  from listings and only listed windows get their element refs
  re-polled, so both discriminators can misread a live hidden member as
  dead (the wake repro). Tree membership *is* the evidence it is
  alive; its death verdict defers to reveal time, where the write
  path's gone grace owns cleanup.
- **Park** — A tracked window that left the tiling tree but waits to come
  back: `ParkReason::Hide` (minimize / app-hide) or `ParkReason::Fullscreen`
  (native fullscreen). One parking map, one reveal funnel.
- **Popup** — A workspace-bound overlay window (dialog / floating panel /
  restricted app): tracked by its Workspace, never tiled, never counted
  against `max_tiles`.
- **Untracked** — A cross-workspace overlay (ADR-0002): store-tracked but
  tree-less; never tiled, never parked, re-raised after every visibility
  change. Reached by the CG window-level gate or the `float_apps` list.
- **Workspace** — The container for one named workspace's tree, popup set
  and monitor seat. Trees hold tiles; popups live on the Workspace too.
- **DisplaySet** — The global workspace pool + per-output assignment
  (which Workspace is visible on which monitor) and the routing policy
  that answers move/switch/topology decisions.
- **LayoutWriter** — The module owning layout-write execution and policy maps
  (skip-if-unchanged, read-before-write, gone grace, pin backoff, misplaced
  sweep) across the `OsAdapter` seam behind `apply` and `sweep_misplaced`,
  with explicit `Instant` timing and caller-supplied gone grace.
- **Listing** — An app's answer to the window poll (`WindowListing` at the
  adapter seam): `Answered` (AX gave the app's window list, possibly
  empty — a closed-only-window app's "zero windows" verdict) or
  `NoAnswer` (AX could not answer at all). Judgment sweeps ask
  `WindowListing::as_answered`: an answered listing is admissible death
  evidence **only for windows whose element no longer answers** — macOS
  Space transitions make apps answer without their off-Space windows (live
  tiled members included), so a live element outranks the omission; a
  dead one (unreadable rect) is judged dead on it. `NoAnswer` is never
  judged on.
- **AX blackout** — The post-wake window where AX answers nothing
  (`NoAnswer` listings, unreadable attributes). No structural judgment
  may run during a blackout; see **Wake resync**. Distinct from an
  answered-empty listing, which IS judgment evidence.
- **Wake resync** — The post-sleep probe-and-commit lifecycle owned by
  `WakeState` in `state::blackout`. `SystemWoke` arms pending state (giving
  `LayoutWriter` patient gone grace); ticks probe AX every 500 ms until an
  app answers or a 20 s deadline commits, then run unified topology healing
  (preserving workspace pills and batched `App identity` discovery) and open
  the post-commit settle window before unreadable elements count as dead.
- **Skip** — The persisted "Not now" verdict for one release tag, recorded
  in `$PENGWM_HOME/skip-update` and owned by `pengwm-daemon/src/update_check.rs`
  (scheduled on thread 0 every 6 hours only while `menubar.enabled = true`,
  spawning a short-lived ephemeral worker for `/usr/bin/curl` when due).
  Silences the update ask for that tag only; a different, newer tag re-arms
  it. Explicit commands (`pengwm update`) never consult it.
- **Top-band learning** — WindowServer-grounded top-row tile clamp
  evidence owned per adapter instance in `DisplayGeometryTracker`,
  promoting an extra per-display top inset after consistent downward
  clamps and resetting when physical geometry changes or the display
  disconnects.
- **Key dispatch** — The single pure decision module (`KeyDispatcher` in
  `key_dispatch.rs`) owning direct keybinds, tmux-style prefix arming
  and timeout (`PrefixConfig`), modifier masking, `SYSTEM_SAFE_SHORTCUTS`
  bypass, and `!Command::is_repeatable()` autorepeat swallowing behind
  one lock and atomic `reload`, keeping `macos::event_tap` to CGEventTap
  lifecycle and FFI marshalling.
- **Menubar dropdown** — PengWM's non-activating, CPU-drawn status-bar
  panel (`macos::menubar`, ADR-0015) replacing native `NSMenu` so opening
  the menubar never loads macOS 27 `NSGlassEffectView` / `AGXMetalG16X` /
  SwiftUI frameworks. Anchored beneath the clicked status icon, wheel-
  scrollable in a single plain `NSView` without `NSScrollView`, dismissed
  and closed on row click, outside click, swallowed `Esc`, Space change,
  hotplug, or disable. _Avoid_: `NSMenu`, popover.
- **UI mode** — The daemon runtime mode active when `[menubar] enabled = true`
  or `pill_enabled = true` at startup. Runs macOS `NSApplication.run()` so
  the in-process **Menubar dropdown** and CPU-drawn workspace pills stay
  active and `NSScreen` display geometry stays fresh across hotplugs.
- **Headless mode** — The daemon runtime mode active when both
  `[menubar] enabled = false` and `pill_enabled = false` at startup. Skips
  `NSApplication.run()` and runs on `CFRunLoopRunInMode` for minimum memory
  footprint; switching to **UI mode** requires a daemon restart.
  _Avoid_: calling `menubar.enabled = false` alone "headless" when workspace
  pills remain enabled (use **menubar-disabled** instead).
