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
  window; store-tracked Untracked overlays and fullscreen-parked windows
  update focused output via their display without altering workspace focus
  (while hidden/minimized parks remain ignored and switch protection blocks
  late notifications). Acceptance never reveals a hidden workspace.
- **Focus reconciliation** — Delta-gated OS focus sync owned by
  `state::focus` at command entry and on the periodic sweep: reads live OS
  `(frontmost pid, focused window)` and runs focus acceptance only when OS
  focus actually changed (or quiet settling is armed), closing event-tap
  races and missed notifications while preserving explicit empty-output
  selections.
- **Click intent** — A passive, listen-only pointer signal from `ClickTap`
  (`LeftMouseDown`, one-shot `LeftMouseDragged` transition, `LeftMouseUp`,
  and tap-disablement cancellation) paired with a single `OsAdapter::classify_click`
  hit-test into a window, desktop, or ignored system UI target. Distinguishes
  a plain click from a continued pointer drag via the lock-free
  `PointerDragSignal` generation counter: eligible window and desktop clicks
  clear switch protection and select their display, visible managed window
  clicks also update workspace focus immediately and arm quiet settling, and
  only a continued non-consumed drag on that press generation can authorize
  **Drag-to-swap**.
- **Drag-to-swap** — User-initiated tile reordering via pointer drag: requires
  live `PointerDragSignal` confirmation for the pressed window, a `WindowMoved`
  displacement past `DISPLACE_GRACE` and `LAYOUT_EPSILON` on an eligible
  visible non-magnified workspace, and a sustained 2 s overlap hold over a
  sibling tile verified against live OS geometry before swapping and marking
  the press generation consumed. Cancelled immediately on wake, Space limbo,
  workspace/layout mutations, release, or tap invalidation.
- **DragState** — The deepened `state::drag` module owning the `PointerDragSignal`
  seam, `PointerPress` intent, and bound `ActiveDrag` timer state alongside
  `StateManager`'s drag handlers and scoped cancellation interfaces
  (`cancel_drag`, `cancel_drag_for_workspace`, `cancel_drag_for_display`,
  `cancel_drag_for_window`), keeping pointer grounding and swap/SnapBack
  guards in one module with high locality.
- **SnapBack** — Restoring a dragged window to its bound workspace's tiled
  geometry via `LayoutWriter` (`apply_layout_at`) when a drag releases before
  the 2 s overlap hold, loses its `PointerDragSignal` confirmation (lost
  `MouseReleased` or tap disablement), or settles for 500 ms with no overlap
  target, revalidating wake judgment, visibility, Space-gate eligibility, and
  non-magnified membership on the bound workspace rather than the focused output.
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
  the first user desktop, which PengWM manages, and later user desktops or
  native fullscreen Spaces (`type 4`), where it preserves window membership
  and locks the Desktop-1 workspace while pausing management actions (system
  Spaces `type 2` stay exempt). Owned
  privately by `SpaceGate` in `state::space_gate` (limbo displays,
  deferred hides, two-tier poll throttle — 100 ms while in limbo or within
  the 1 s post-`ActiveSpaceDidChange` settle window, 2 s idle safety-net on
  Desktop 1 — plus immediate notification/command refresh and fail-open
  recovery), with all hide actuation executing through unified
  `hide_windows_for_workspace` and optional `locked_indicator` UI feedback.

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
  `OsAdapter` seam): `Answered(Vec<WindowId>)` or `NoAnswer` (AX could not
  answer at all). Separates **readiness evidence** from **retirement evidence**:
  the wake probe (`probe_ax_ready`) requires at least one `Answered` listing
  with a non-empty manageable window list before committing a **Wake resync**,
  whereas retirement sweeps ask `WindowListing::as_answered` so an `Answered`
  listing (even empty — a closed-only-window app's "zero windows" verdict)
  is admissible death evidence **only for windows whose element no longer
  answers**, while `NoAnswer` is never judged on and live elements outrank
  off-Space omissions.
- **AX blackout** — The post-wake `Pending` blackout window where AX answers
  nothing (`NoAnswer` listings, unreadable attributes). Both recovery sweeps
  and AX-dependent judgments stay suppressed while `WakeState` waits for a
  readiness probe or the 20 s deadline; see **Wake resync** and **Wake settle**.
  Distinct from an answered-empty listing, which IS retirement evidence in
  normal operation.
- **Wake resync** — The post-sleep three-phase (`Normal` → `Pending` →
  `Settling`) lifecycle owned by `WakeState` in `state::blackout`.
  `SystemWoke` immediately cancels any in-flight drag and arms `Pending`
  (granting `LayoutWriter` patient **Gone grace**); ticks probe AX every
  500 ms via `probe_ax_ready` until an app answers with windows or a 20 s
  deadline forces commit, then re-attach observers, poll PIDs, commit into
  **Wake settle**, run unified topology healing (retaining workspace pills
  and batching `App identity` discovery), and re-tile visible workspaces.
- **Wake settle** — The 10 s `Settling` phase opened when a **Wake resync**
  commits: recovery sweeps (`may_recover`) may run on fresh listings, while
  AX-dependent judgments (`may_judge_ax` — element-unreadable retirement,
  hidden-state reconcile, fullscreen entry/exit probes, drag-move/tick
  evaluation) stay suppressed and deferred fullscreen probes queue until the
  settle window expires back to `Normal`.
- **Gone grace** — The write-path death timer in `LayoutWriter` supplied by
  `WakeState::gone_grace_at(now)`: `NORMAL_GONE_GRACE` (250 ms) in `Normal`
  operation, expanding to `WAKE_GONE_GRACE` (10 s) across both `Pending`
  (**AX blackout**) and `Settling` (**Wake settle**) phases so slow-waking
  window elements are never untracked on transient `Gone` writes.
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
- **Menubar dropdown** — PengWM's non-activating status-bar panel
  (`macos::menubar`, ADR-0015). Its CPU-drawn content avoids the native
  `NSMenu` Liquid Glass path. A row-sized hover highlight moves without
  repainting the content. Anchored beneath the clicked status icon, wheel-
  scrollable without `NSScrollView`, dismissed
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
