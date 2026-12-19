# Changelog

## v0.6.30 — Fullscreen Space limbo and locked workspace indicator (2026-12-18)

- Treat macOS native fullscreen Spaces (`type 4`) as Space limbo alongside non-first user desktops (keeping `type 2` system Spaces such as Mission Control exempt), locking that display's Desktop-1 workspace so accidental workspace switches while in fullscreen cannot trap hidden workspaces behind a fullscreen app.
- Fix `workspace-N` and `move-window-to-workspace-N` gating across global-pool workspaces: refuse pulling hidden workspaces onto a Space-limbo display and refuse targeting a locked visible workspace, while allowing focus-only jumps to managed displays and allowing managed displays to pull or move windows into hidden workspaces whose last monitor entered Space limbo.
- Skip Space-limbo displays in directional monitor commands (`focus-display-*`, `move-window-to-display-*`) on 3+ monitor setups while keeping escape from Space-limbo displays working.
- Track `focused_output` when `Cmd+Tab` / app activation focuses a fullscreen-parked window (matching clicks) and defer fullscreen exit reconciliation while its display is in Space limbo.
- Add hot-reloadable top-level `locked_indicator = true` setting that flashes a monochrome `"{number} · {name} · locked"` pill on refused `workspace-N` requests and shows a muted monochrome `locked` badge in the Menubar dropdown.
- Amend `ADR-0007` and update `CONTEXT.md`, `GLOSSARY.md`, architecture, specs, and user documentation.

## v0.6.29 — Prevent post-wake window position swaps (2026-12-15)

- Fix windows swapping positions inside a workspace after wake by deepening `DragState` into a pointer-grounded, workspace-bound module backed by the passive `ListenOnly` `ClickTap` (`PointerDragSignal`), preventing OS/wake `WindowMoved` notifications, hidden-workspace clamps, magnified overlays, or unreadable live geometry from triggering phantom swaps or blackout snap-backs.
- Keep 10 s `WakeState` gone grace and suppress AX-inferred retirement, hidden/fullscreen reconciliation, and fullscreen entry probes throughout the entire post-commit `Wake settle` window (anchored after synchronous observer replacement and polling complete), with deferred fullscreen probes re-checked once settle expires.
- Avoid AX observer churn during post-wake blackout probes via non-mutating `OsAdapter::probe_ax_ready`, replacing observers once on commit before the authoritative window poll.
- Update `GLOSSARY.md`, `CONTEXT.md`, and `docs/architecture.md` with the deepened `WakeState` and `DragState` semantics.

## v0.6.28 — Codebase cleanup and reliability fixes (2026-12-14)

- Fix `window_writer` reporting `Ok` instead of `Pinned` when the final geometry write attempt leaves the window frame unchanged, and avoid nudging on the last attempt.
- Fix `ax_element::get_window_rect` to reject failed `AXValueGetValue` unpacks instead of returning a zeroed rectangle.
- Fix `install.sh` warning output when falling back from an unwritable prefix and guard `--version`/`--repo` against missing arguments.
- Modularize the macOS menubar dropdown into focused submodules, share overlay capsule helpers with workspace pills, and deduplicate state management, CLI/config, and macOS adapter code.
- Embed the PengWM demo in the README as four inline animated WebP clips.

## v0.6.27 — Lower daemon and dropdown memory on macOS (2026-12-12)

- Enable macOS space-efficient allocation for the daemon by default. Explicit allocator settings still take precedence, and PengWM keeps its default out of child processes.
- Skip creating an AppKit application in Headless mode. A live release test measured about 4.7 MB peak physical footprint.
- Reuse CPU-painted dropdown strips and cap the panel at 400 points. All rows remain reachable by scrolling, and clicks and hover highlights follow the displayed row positions.
- Tall dropdowns still exceeded the 10 MB peak memory goal in isolated stress tests. Reducing the cost of opening and scrolling large menus remains an opportunity for a future update.

## v0.6.26 — Lower dropdown scrolling and workspace pill memory (2026-12-11)

- Reuse rendered rows in tall menubar dropdowns to reduce memory spikes during scrolling. Preparing those rows uses more memory when a tall dropdown first opens.
- Draw workspace pill labels directly in the capsule and keep them available as static text to Accessibility.

## v0.6.25 — Lower menubar hover memory on macOS (2026-12-11)

- Move the hover highlight independently so crossing menu rows no longer repaints the entire dropdown or triggers large graphics memory spikes during repeated hover transitions.

## v0.6.24 — Lower memory use in the menubar and AX sweep (2026-12-08)

- Replace the native menubar menu with a CPU-drawn dropdown that avoids loading the macOS Liquid Glass rendering stack when opened.
- Build the dropdown from one shared workspace snapshot and reuse app labels across windows.
- Prune stale Accessibility elements directly against the tracked window index, without allocating temporary collections.
- Rust integrations that implement `OsAdapter` or construct menubar state should update to the membership predicate and shared label and snapshot types.

## v0.6.23 — Smaller daemon and faster layout (2026-12-08)

- Stream split rectangles directly through the layout tree, reducing temporary allocations during layout and drag handling.
- Reduce idle Native-Space, display, app discovery, and window classification work.
- Run IPC, signal handling, and child reaping on the main run loop and trim the release binary.
- Release macOS observer and per-app resources through unified lifecycle paths, and retire windows through synchronous membership updates.
- Prevent stale layout writes from counting twice toward the learned top inset after display changes.

## v0.6.22 — Reliable focus watching, single-process UI, and low-memory runtime (2026-12-05)

- **Fixed: click-focusing between applications and across displays (ADR-0013, Spec 0006).**
  - Fixed `ns_workspace` PID extraction to read `NSWorkspaceApplicationKey`
    (`NSRunningApplication::processIdentifier()`), restoring `AppActivated`
    events that were previously dropped when reading the pre-10.6 key.
  - Deepened `WindowObservation` with per-notification app-level dedupe/retry
    (including `AXMainWindowChanged`), self-healing missing observers on
    activation and the 2 s sweep, frontmost-PID gating on background
    `AXMainWindowChanged`, and memoized `AXFocusedWindow` → `AXMainWindow`
    fallback behind `MacOsAdapter`.
  - Added delta-gated OS focus reconciliation at command entry (before
    Native-Space gate refusal) and on the 2 s sweep, async focus/click
    transition guards (`PendingFocusTransition`), cross-workspace `Untracked`
    overlay output targeting, and a separate passive
    (`kCGEventTapOptionListenOnly`) left-mouse-down click-intent observer
    handling bare desktop clicks, full-display overlays, and switch-protection
    supersession while preserving explicit empty-output selections.
  - Retired `StateManager.frontmost_pid` and narrowed
    `DisplaySet::active_workspace_idx`.
- **Changed: single-process menubar, CPU-drawn workspace pills, and Headless mode (ADR-0011, ADR-0012).**
  - Folded the menubar status item and workspace pills into the single
    `pengwm` binary with immediate main-loop wakeups, replacing vibrancy pill
    views with CPU-drawn capsules and adding Headless mode
    (`menubar.enabled = false` and `pill_enabled = false`) for minimum memory
    footprint.
- **Refactored: dependency pruning and zero-thread config watching.**
  - Replaced `notify` with a zero-thread `ConfigWatcher`, deepened `macos::cf`
    and `config::loader` (upgrading to `toml` 1.2), and pruned unused crates
    and `objc2` features.

## v0.6.21 — Unified macOS window observation lifecycle (2026-12-04)

- **Refactored: unified `WindowObservation` lifecycle.** Consolidated per-app
  AX observers, uniform per-window notification enrollment, cached window
  elements, stale-element replacement, retirement, and age-bounded renewal
  behind one macOS observation owner.
- **Improved: non-blocking window retirement (ADR-0010).** Evicting, pruning,
  or replacing cached window elements now retires Rust registration records
  atomically without synchronous `AXObserverRemoveNotification` mach RPCs,
  eliminating main-thread stall risk on unresponsive apps while preserving the
  15-minute `ObserverAgeBound` reset ceiling.
- **Docs:** added ADR-0010, updated `CONTEXT.md` and focus-timing research
  notes, and captured the workspace command focus spec (Spec 0006).

## v0.6.20 — Daemon architecture hardening & key-dispatch fixes (2026-12-02)

- **Fixed: top-level `prefix` setting in `config.toml`.** `prefix = "..."` at
  the top level of `config.toml` no longer fails keybind parsing or falls back
  to defaults.
- **Fixed: autorepeat suppression for one-shot/toggle chords.** Held
  non-repeatable chords (`toggle-popout`, `toggle-magnify`, `close`, workspace
  switches, etc.) now swallow OS key repeats cleanly without bouncing or typing
  into the focused app.
- **Fixed: wake resync pill retention & batched `App identity`.** Wake resync
  shares incremental topology healing so workspace pills stay coherent and app
  identity lookups batch once per discovery pass; window write grounding uses
  consistent tolerances across initial and retry writes.
- **Refactored: deeper daemon modules.** Consolidated `LayoutWriter`, private
  `WakeState`, `macos::window_writer`, per-adapter `DisplayGeometryTracker`,
  single-lock `KeyDispatcher` with single-pass startup config resolution,
  private `SpaceGate` with unified hide actuation, and `SessionPersistence`
  (merging placement seatbelt and live recovery); retired dead `wm_reset` code
  and unused `PillCard::center`.

## v0.6.19 — Window pop-out (2026-11-24)

- **New: Option+P toggles pop-out.** Take the focused tileable window out of
  the layout without moving it, then press Option+P again to rejoin. On a
  full workspace it travels as overflow until a tile slot opens.
- **Focus:** popped-out and untracked windows keep keyboard focus on
  same-display workspace switches if they were already focused.
- **Fixed:** the global keyboard tap uses the correct handle to recover
  after macOS disables it and releases its resources on daemon shutdown.

## v0.6.18 — Membership and focus internals (2026-11-12)

- **Refactored: membership transitions.** Admission, transfers, parking,
  return, and removal share one implementation while preserving workspace
  ownership, overflow intent, placement ordering, and Native-Space gating.
- **Refactored: focus timing and acceptance.** One private module owns quiet
  work, switch protection, and settled focus memory. Each decision uses one
  timestamp throughout; existing focus delays and fallback rules remain.
- **Testing:** deterministic focus deadline and lifecycle regressions, plus
  native fixture checks for focus correction, hidden-workspace rejection,
  empty-output selection, transfers, minimize/return, and restart recovery.

## v0.6.17 — Workspace placement and recovery (2026-11-12)

- **New: local overflow overlays.** Windows opened on a full workspace wait
  there and travel with explicit workspace switches until a tile slot opens.
  Returning and explicitly placed windows keep their selected home.
- **New: verified live-window restore.** Surviving windows with unique,
  verifiable identities recover their workspace and pending order after a
  daemon restart. Unverifiable windows follow fresh-window routing.
- **Changed: eight numbered defaults.** Workspaces now default to `ws-1`
  through `ws-8`; custom names remain configurable through `[[workspaces]]`.
  Existing default sessions migrate while preserving their saved topology.
- **Fixed: hide/show could leave windows untiled.** Hiding a workspace now
  clears stale layout-write backoff so showing it retries the tile write.
- **Fixed: Alt-8 workspace bindings.** Corrected the ANSI 8 keycode for
  switching and moving windows, including configured keybind parsing.

## v0.6.14 — Native Space gating and geometry fixes (2026-11-03)

- **New: native Space gating per display.** PengWM manages each display's
  first user desktop and pauses OS writes on its other user desktops while
  preserving window membership. Returning to the managed desktop runs a
  scoped resync (ADR-0007).
- **Removed: workspace HUD and custom bar reservation.** The menubar status
  item remains; tiled windows no longer reserve a strip for the retired bar.
- **Fixed: dialogs could create a display-wide top gap.** Only top-row tiled
  windows with repeated, WindowServer-verified downward clamps can teach an
  extra inset. The inset adds only the correction beyond the current macOS
  `visibleFrame` area, and its evidence resets when physical display geometry
  changes (Spec 0002).

## v0.6.13 — Topology no longer re-homes members (2026-11-03)

- **Fix: windows no longer migrate back to workspace 1 on their own.** A topology sync (monitor add/remove/resize, sleep/wake handshake, or geometry drift from learned top bands / AppKit insets) used to call `wm_reset`, which wiped every workspace tree, the window store, and the placement seatbelt, then re-routed all members as fresh births. Unassociated apps (no routing rule) fell through to the active seat, which after the fresh assemble was always workspace 1. Topology changes now heal incrementally (reseat + relayout + park) and never re-home members; manual moves and the visible arrangement survive. The seatbelt is preserved across resets. (ADR-0006)


## v0.6.12 — HUD hotplug + WM reset + focus truth (2026-11-01)

- **New: the built-in game ignore layer.** Every game and game client is
  routed untracked — never tiled, floats over workspace switches — for
  **all users, config-independent**: a permanent layer
  (`BUILTIN_GAME_FLOAT_APPS`) merged under the user's `[windows]
  float_apps` (which now genuinely matches by bundle id *or* app name,
  honoring the config doc). Launchers/clients: Steam, Epic Games
  Launcher, GOG Galaxy, Battle.net, Riot Client, EA app, Origin, Ubisoft
  Connect, Amazon Games, Rockstar Games, Heroic Games Launcher, GeForce
  NOW, Moonlight, Prism Launcher. Runners: Whisky, CrossOver, PlayCover.
  Native games: World of Warcraft, Diablo IV, Hearthstone, StarCraft II,
  Minecraft (game + launcher), Baldur's Gate 3, Civilization VI.
  Matching is case-insensitive; the user list covers the tail (test
  pinned: the builtin layer survives a fully custom `float_apps`).

- **New: focus follows the actually-focused window (Spec 0001 focus
  ladder).** Click/bounce storms (macOS reporting `126 → 30556 → stale
  61` with the *stale* event arriving last) used to poison the WM's
  focused-workspace memory — clicks seemed to do nothing, and keybinds
  acted relative to the wrong side. Every focus event now marks the
  memory dirty; after 250 ms of quiet the tick re-reads the OS's
  settled truth (`frontmost pid + its actually-focused window`) and
  commits that. Fallback ladder: no OS focus → the last focused window
  (if still a visible member) → the focused-workspace seat stands (the
  i3 no-reverse-switch rule). The "last focused window" memory is owned
  by the settle commit only — storm arrivals cannot poison it.

- **Moved: pill rendering into the menubar process.** The daemon drew
  its own pill windows, and after every hotplug AppKit's screen cache
  in that process defaulted them to the primary's top-left (the
  daemon runs its own run loop, so AppKit's screen-list maintenance —
  which the constraint/refresh workarounds kept losing to — never
  engages). The menubar, running a real `NSApplication.run()` loop,
  maintains its screens the normal way: the daemon now plans the
  cards (dead-center precomputed in AppKit space from the same
  display snapshot the tiler uses — pill and tile placement can never
  disagree), pushes them over the existing bar channel
  (`BarMessage::Hud` / `HudHide`, cached + replayed alongside
  `State`), and the menubar's 30 ms timer drain creates/restyles/
  orders the pill windows on the main thread. The daemon keeps none
  of the window machinery (no `NSWindow`, no subclass, no
  coordinate-facing AppKit in the daemon at all).
- **Fixed: keybinds acted from the wrong monitor after clicks.** The
  workspace-resolution ask consulted the pid-membership heuristic
  *before* the explicit focused-output cell — against its own
  documented order ("the pid heuristic is fallback only"). With a
  stale `frontmost_pid` (observable in the field trace: `focus_display
  Left workspace 0 -> 1` while the click had named a window on the
  other monitor), "where am I" was hijacked from fresh focus truth and
  every directional keybind answered from the wrong side; the settle
  commit now also keeps the frontmost cell current for the fallback.
- **New: full WM reset on any topology change.** Incremental topology

  repair patched member state piecemeal, and every observed failure
  this session was some stale derived corner surviving it (a band
  ratcheted from a width pin, seats pointing at a monitor that no
  longer exists, a CG id change orphaning state keyed by the old id).
  Any actual topology change — add/Remove/Resize events, missed
  events caught by the 2s tick, wake resync — now resets the whole
  derived world instead of repairing it: fresh `assemble` (no
  session), fresh store, fresh write cache, bands discarded, then
  every tracked **member** re-routes through the same
  `WindowCreated` handler boot feeds (config routing → active seat).
  What survives is exactly what the OS owns: element caches, keybind
  state, the menubar contract. What does not: popup parking, magnify
  pins, manual moves — members re-route as births; that is what
  "reset" means. Guarded by a 1.5s cooldown (a replug's event burst
  resets once; suppressed changes fall back to the incremental heal)
  and a zero-display guard (mid-un-plug never assembles against
  nothing). Verified by four new state tests plus the whole topology
  suite, which now heals through the same path unchanged.
- **Fixed: Firefox's `AXDialog` lie froze ordinary windows as popups.**
  A fresh read during the reset/boot after a topology change saw two
  ordinary Firefox dev-edition windows claim `AXDialog` (the same
  windows read `AXStandardWindow` in the prior session), and
  first-classification-wins froze the lie in — windows floating
  unassigned forever. Classification now resolves `AXDialog` claims
  against the window's own resizable-ness (`refine_dialog_class`):
  size-settable ⇒ ordinary window; fixed-size ⇒ dialog fate stands.
  Verified live: both reported windows re-classified Standard and
  routed into their config home (Browsing×2). Every fresh
  classification also logs `classified win/id class` so an app's
  truth-vs-lie question decodes straight from the log.
- **Fixed: phantom AX writes left windows parked with the layout fully
  applied.** After repeated display hotplugs, Firefox's AX element
  conversation corrupted: geometry writes "succeeded" with the AX
  readback echoing the target, but the window server had the real
  windows parked at the hide rect (the monitored split: daemon
`pengwm state` said visible-at-tiles, CGWindowList said parked-at
  hide-corner; also the "switching stops showing windows" report).
  Every layout write now verifies against the WindowServer's own
  frame for the window id (`cg_window_level::window_cg_frame` —
  CGWindowListing bounds, off-screen windows included), and a verdict
  the CG contradicts re-resolves the element from scratch + retries
  once, then reports an honest `Pinned { actual: CG }` instead of a
  phantom Ok. The Firefox minimum-width wedge (width refuses, position
  + height land) is treated as landed rather than pinned-forever.
  Verified live: the re-resolve fires on the first phantom, both
  windows land at their tiles.
- **Fixed: HUD never drew the second monitor after it was plugged in
  while PengWM ran.** Two layers of fix:
  - Placement read AppKit's `NSScreen` list, which lags CG after
    a hotplug; every flash logged
    `hud card dropped: display N has no matching NSScreen` forever.
    The executor now positions straight from the daemon's own
    `active_displays()` snapshot (the same source the tiler uses —
    pill and tiles can never disagree about which monitors exist),
    with one AX→AppKit center-point conversion verified against
    `NSScreen.frame` on the reporting machine.
  - CG-aware placement alone was still blocked by `NSWindow`
    silently consulting AppKit's cached screen list: the freshly
    re-plugged display isn't in that cache, and the pill was clamped
    into the primary screen's corner (window server reported
    `X=0, Y=0`). The pill window is now a one-method `NSWindow`
    subclass that refuses `constrainFrameRect:toScreen:` — frames
    go to the window server, which knows every screen without
    AppKit's cache. Verified live on the reporting machine: flash
    after replug landed both pills at their displays' usable-area
    centers (primary 828/590, left monitor **-651/564**), zero
    card drops.
- **Fixed: band learning mis-attributed width pins as top bands.** A
  write pinned on *width* with its top edge exactly on target learned
  `actual.y - frame.top` as a fresh band — the sampled delta (y=238 vs
  frame top 153 → "85px") authored the sticky vertical-shrink on the
  left monitor, immune to workspace switches because bands ratchet
  upward. Bands now learn only from writes where the top edge actually
  renormalized (`actual.y != target.y`); real bands re-teach within one
  write, so nothing else changes. Verified live: same write pattern,
  zero band learnings after the fix.
- **Learned top bands die with their display** (pruned at every
  topology sync): a re-plugged monitor re-teaches from live
  renormalizations instead of inheriting the previous session's band —
  the source of per-session strip-size variance (60px today, 85px
  before).
- Note (not fixed): Firefox Developer Edition windows on the left
  monitor pin at 599px width — every tile write asks 582.5 and
  WindowServer keeps 599 (position adjusts, height responds: a real
  per-window minimum-width refusal). The WM leaves them pinned with
  15s backs; a band-accurate fix belongs to per-window min-size
  awareness ("accept real min width and re-split around it").

## v0.6.11 — Workspace HUD (2026-11-01)

- **New: transient workspace HUD** (Spec 0001,
  `docs/specs/0001-workspace-hud.md`). One dark translucent pill per
  monitor, centered on the screen, monospaced: `2 · Browsing` — the
  focused monitor brighter. Flash on explicit context changes only (`workspace-N`,
  `focus-display-*`, and the new recall), never on background routing.
  While the `alt-space` prefix chord is armed the pills stay visible with a
  `»` marker — the HUD doubles as the prefix indicator. A new
  `Command::HudToggle` (`hud-toggle`, CLI `pengwm hud-toggle`, default
  keybind `alt-w` — the planned `prefix, h` was rejected: follow-ups
  inherit the prefix modifiers, colliding with focus-left). The daemon
  draws its own panels (no child process, no IPC); pills are
  click-through, floating-level, join all spaces (over native fullscreen
  too). Config knobs: `hud_enabled` (default on), `hud_duration_ms`
  (default 500). The removed v0.5.2 bar stays retired; its geometry
  scaffolding keeps the persistent-bar option open.
- **Fixed: HUD flash leaked ~2 KB each.** The flash runs AppKit calls on
  the daemon's pool-less CFRunLoop thread; without an `autoreleasepool`
  the per-flash helper objects (screens array, description dicts,
  label/text temps, frames behind `setStringValue`/`sizeToFit`/
  `setFrame_display`) autoreleased and outlived the flash — measured
  ~2.4 KB per flash, linear and unrecovered (Leopard's classic
  pool-less-thread signature; `ns_workspace::screen_top_insets` dodged
  the same trap with its own pool). Whole executor pass now runs in one
  pool; 1,800-flash stress settles *down* (~37.7 MB, flat). 

## v0.6.10 — Multi-monitor repairs (2026-11-01)

- **Fixed: focus events could reverse-switch workspaces.** Switching to a
  workspace whose app already had windows parked on the hidden side let an
  app-wide activation (`ActivateAllWindows`) report focus for a *hidden*
  workspace's window; when the stale event landed just past the 150 ms
  switch debounce, `on_window_focused` dragged the old workspace back into
  view. i3 enforces the "focus never moves workspaces" rule by construction
  (unmapped windows cannot be focused) — pengwm now enforces it explicitly:
  a focus event for a window on a hidden workspace is stale noise,
  recorded nowhere, flipping nothing, no matter when it arrives. Explicit
  switches also focus the window only (`frontmost` dedup on `activate_app`)
  instead of re-raising the whole app.
- **Fixed: cross-output workspace switches no longer steal workspaces.**
  Switching to a workspace visible on another output *swapped* it with the
  current one — a reseat-both-trees operation requiring per-window
  cross-display AX writes. WindowServer silently drops cross-display
  writes for wedged windows (err=0, readback unchanged — observed with
  AirPlay Sidecar displays), stranding one workspace stacked exactly over
  another. Now i3 semantics: focus moves to the output showing the target
  workspace; a workspace only moves between outputs by an explicit
  command (`SwitchDecision::focus_only`).
- **Fixed: the Sidecar renormalization/pin loop — learned top bands.** An
  AirPlay Sidecar display enforces a top placement band on AX geometry
  writes even though AppKit's `visibleFrame` reports the full frame (the
  menu bar is auto-hidden and invisible, but reserved); every tiled
  target violating it renormalized identically, forever, in a visible
  jump-snap-back cycle. Three parts:
  - the menu-bar inset is now read from *every* screen's own
    `visibleFrame` (frame-relative math — the old global-coords arithmetic
    was only correct for the primary at y=0), not the primary's;
  - when a write's readback renormalizes, the enforced band is *learned*
    (`cg_display::learn_top_band_from_window_rect`, clamped, only-ever-up)
    and merged above the AppKit inset into `DisplayInfo`, so tile targets
    are born convergent after one observation;
  - a post-write "unchanged readback" now triggers one same-display
    wedge-unlock nudge (2px) — empirically, any successful same-display
    write re-syncs WindowServer's mapping after which cross-display
    writes land. If the nudge does not unlock, the outcome is reported
    as `Pinned` (not `Drift`), so strikes → backoff → the cap apply.
- **Pinned writes now cap out.** `PIN_CAP = 5`: after five futile strikes
  at the same target, the writer stops retrying outright (i3: never fight
  a losing write forever) — before, a chronic mismatch re-wrote every
  15s. Heals immediately on target change or a landed write.
- **Fixed: hidden windows parked onto the neighbor's screen.** `BottomEdge`
  parks now sit at the bottom-right corner of the *globally rightmost*
  live display, not the workspace's own monitor — with a monitor to the
  right, its own "corner" continues onto that neighbor's screenspace, so
  hidden windows sprawled visibly across monitor 1. The Mission-Control
  escape-hatch sliver stays, now on the far-right edge where nothing
  overlaps. `TopologySync::repark` re-parks at fresh geometry when the
  rightmost monitor changes.
- Boot log label: `[7/6]` → `[7/7]`.

## v0.6.9 — New windows open where you are (2026-10-28)

- **New windows open on the current workspace, not their remembered one.**
  Routing a birth no longer consults remembered placement — neither last
  session's (bundle, title → workspace) memory nor the successor ask that let
  an app relaunch inherit its dead window's home. The precedence is now:
  seatbelt (same-window rediscovery only) → config routing (`apps = [...]`)
  → the active workspace. Session restore is untouched (topology, active
  workspaces, gaps), and placement records are still projected into
  `state.toml` — but as diagnostic data nothing consumes (ADR-0005).

## v0.6.8 — Memory and the tick's reads (2026-10-23)

- **Fixed: unbounded memory growth at idle.** The daemon never drained
  an autorelease pool: its main thread runs a bare `CFRunLoop`, so every
  AppKit/Foundation call's autoreleased temporaries stayed reachable
  forever — `leaks` reported almost nothing while RSS climbed ~2.7 MB/min.
  The dominant source, measured on a live daemon: every
  `NSWorkspace.runningApplications()` scan materializes fresh
  `NSRunningApplication` objects, and the dead-pid sweep (1s) plus the
  new-window sweep (2s) ran ~90 scans/min × every running app ≈ 10,300
  objects/min, exactly matching the heap delta. Every AppKit touchpoint
  (`ns_workspace`'s scans, the notification blocks, `frontmost_pid`,
  `activate_app`, `menu_bar_height`) now owns one autorelease pool per
  call: the churn drains at the seam instead of piling up in the
  pool-less runloop.
- **The tick reads only what its verdicts can use** — steady-state AX
  traffic roughly halved, with the measured hot stacks gone:
  - **App identity is one memoized ask at the `OsAdapter` seam**
    (`app_identities`, batched for a pass; `app_identity` for events).
    Resolution used to cost two full `runningApplications` scans per pid
    per sweep — O(apps²), each `processIdentifier()` a synchronous XPC
    round trip — now one scan per miss wave, memoized per pid, GC'd
    against the live-pid snapshot so a recycled pid can never inherit a
    dead app's identity. Per-event identity reads (routing, placement
    capture, bar labels) hit the memo. `AppIdentity` moved to the
    adapter seam; GLOSSARY records the term.
  - **The hidden reconcile polls only windows whose verdict it can act
    on**: tree/popup members + Hide-parked. Fullscreen-parked windows
    and Untracked overlays were read every second and the answer
    discarded by construction. Membership is also one pass over the
    trees instead of an arena walk per window.
  - **The misplaced sweep plans its reads** (`LayoutWriteCache::sweep_plan`):
    only at-target windows past the write grace get their actual read
    (the drift detector); unsettled windows are already scheduled for a
    write, so their workspace re-applies without one — popups and the
    drag window were read every sweep and discarded. An expired pin
    backoff re-arms the sweep's retry through the re-apply; the pin's
    cadence is untouched.
  - **The Enhanced-UI guard borrows an app-element memo**: one app
    element per pid (evicted via `forget_pid`) instead of one per
    layout write — each write drops from ~3 synchronous round trips to
    the one flag read.
- **Interned CF strings** (`macos::cf_intern`): AX attribute names and
  CG dict keys are one interned `CFStringRef` per constant for the
  process lifetime, not a fresh `CFString` per AX call on the hot
  thread. `cg_window_level`'s single-window query deliberately has no
  snapshot cache: first-classification-wins makes a stale snapshot's
  `None` answer misroute a level≠0 overlay (documented at the site).
- **Seatbelt boundedness**: the placement map's entries die with the
  pid by design, so a churn-heavy app was the one unbounded map left —
  `note_where` now keeps the newest 8 records per pid (`noted_at`);
  the successor ask's candidates are always the recent ones.
- **Build footprint**: `tokio` narrowed to `sync`-only (the daemon
  never enters a runtime), a tuned `[profile.release]` (thin LTO,
  codegen-units=1, strip), and both UDS accept loops replaced the 25ms
  would-block spin with `poll(2)` — clients still connect instantly,
  the socket-identity tick rides the timeout, and ~80 wake-ups/s are
  gone. Plus in-place `window_count`, a lazily-formatted transient log,
  and one prefix lock per keystroke.

## v0.6.7 — Windows come home (2026-10-22)

- **Fixed: windows jumping workspaces after sleep.** A window parked on
  a hidden workspace (moved there, then sleep) woke up on whatever
  workspace was open at wake. Root cause chain: the wake resync only
  re-polls *listed* windows, so a hidden member's element ref went
  stale; macOS omits off-Space windows from its listings; and once the
  settle window passed, the listing diff's element probe misread the
  live window as dead, untracked it, and rediscovery re-homed it onto
  the active workspace. Two fixes: the listing diff now **never judges
  a hidden-workspace member** (tree membership is the evidence it is
  alive; a genuinely closed one drains through the write path's gone
  grace when its workspace is next revealed), and the new
  **placement seatbelt** (`state::placement::where_should`) re-homes
  any rediscovered window to where it last lived instead of the
  active-workspace fallback. Two wake tests pin the repro.
- **Placement is continuously maintained and persisted.** The
  seatbelt's identity (bundle + title) is captured at the moment a
  window's placement changes — including park time, so minimized
  windows keep their home — and the session snapshot is a projection
  of it: no quit-time identity read storm, and a throttled periodic
  save (≤10s stale) means a crash no longer costs the session's
  arrangement. The quit funnel lost its `cfg!(test)` guard (the I/O
  seam is the path argument) and the dead `session::clear_default` is
  gone.
- **`state::placement` is now one deep module**: one ask
  (`where_should` — seatbelt, then durable memory) and one write
  (`note_where`) behind a small interface; the reveal funnel gained
  the placement ask it was missing, and `DisplaySet::index_of_name` is
  the one name→index conversion.

## v0.6.6 — The wake settle window (2026-10-21)

- **Fixed: tiling after sleep.** The Space-switch fix's element probe
  was too eager at wake: the resync commits on any answered listing
  while window-element reads can still be blacked out, so the probe
  read a live window's element as unreadable, judged it dead, and
  untracked it in the same pass — and tiling broke after every sleep.
  The probe now inherits the wake patience the write path already
  had: the resync's commit opens a settle window (10s, the same
  "post-wake AX is still settling" grace the write path uses), inside
  which an unreadable element is the blackout's signature, not a
  death; the sweep re-judges once it passes, and genuinely closed
  windows' dead elements still testify against them then. The
  commit pass's own untrack was removed (it could judge nothing
  inside the window it had just opened). Two wake tests cover the
  regression face and the re-timed cleanup.

## v0.6.5 — A live element outranks a listing omission (2026-10-20)

- **Fixed: Space switches no longer lose windows' workspaces.** A
  window that went native fullscreen (its own macOS Space) came back
  routed onto whatever workspace was *active* after the user switched
  Spaces and returned — Firefox ws1→ws2, DrRacket ws3→ws1. The chain:
  while a window's Space is inactive, its app answers `kAXWindows`
  without it — visible tiled members included — and the listed-set
  sweep judged that answered omission a death, untracking the window
  outright (routing verdict, pid map, park entry and remembered
  workspace all destroyed). The next sweep rediscovered the window
  fresh, re-routed it onto the active workspace, and the refused first
  write parked it there. The listing diff now checks the window's
  element before judging: a live element (its rect still readable)
  outranks the omission — a listing artifact, not a death — while a
  genuinely closed window's dead element is judged dead exactly as
  before, so the fast close-detector keeps its speed. Real deaths stay
  owned by the destroyed notification, app termination, and the
  dead-pid sweep. The GLOSSARY's Listing entry records the sharpened
  judgment rule; two state-loop tests replay the full symptom chain
  (parked-window and visible-member faces).

## v0.6.4 — One read per owner (2026-10-20)

- **Drag detection restored for sweep-discovered windows; the AX
  registration dedupe is per (window, notification).** The registration
  bookkeeping deduped on window id alone with one set shared across
  notification types: the poll registered destroyed and then silently
  skipped moved — so `kAXWindowMovedNotification` was never registered
  by the poll path for any window, and drag detection (swap-on-hold,
  snap-back) for windows discovered by the 2s sweep with no
  `WindowCreated` notification (Firefox tear-offs, incognito) never
  fired. Keying per (window id, notification) registers both, each
  exactly once per observer lifetime. The `WindowCreated` callback's
  direct registrations stay direct, deliberately: it is a free C
  callback holding only the ObserverContext, and the element it fires
  on is the freshest evidence of the live element — the duplicate the
  next poll makes is tolerated by AX and bounded by the age refresh.

- **A client that never EOFs can no longer wedge the IPC pool.** The
  command server read until EOF with no timeout, so a client that
  wrote a command and never shut down its write side parked a pool
  thread in `read` forever; 32 wedged threads was "ipc thread pool
  full" and every CLI command failing until restart. Each read now
  carries a 5s timeout that fires as `WouldBlock` — the loop's
  existing end-of-payload path — so a stalled client frees its thread,
  and a partially-sent payload gets the same Invalid-JSON error a
  garbage payload gets.

- **Window creation pays one identity resolution per pid, not five
  NSWorkspace scans per window.** One routing pass re-read the app's
  bundle id four times and its name once — each a linear walk of
  `runningApplications` — so an app launching ten windows did ~50
  scans. The pass resolves bundle + name once and threads them down
  through the existing funnel; the burst discovery loop routes every
  window of an app against the same answer. Every check now also
  matches the same resolution instead of consecutive live scans.
  Precedence (CG level → restricted → float → tile) and placement
  memory's hit-once consumption are untouched.

## v0.6.3 — The sweep owns its reads (2026-10-20)

- **Install replaces binaries via temp file + rename, never truncating
  the live inode.** The previous in-place write left a window where
  `pengwm` was a half-written file — a daemon crash, a restart, or
  `pengwm update` running while the binary was executing could leave a
  truncated or busy binary. The new binary is written to a sibling
  temp file and renamed over the old one (atomic on the same
  filesystem), so the running inode is never touched mid-write.

- **Idle AX traffic roughly halved: the sweeps own their reads.** Every
  recurring sweep used to re-derive shared answers once per item — the
  1s hidden reconcile rebuilt the app element and re-read app-hidden
  for *every* window (N windows on one app = N reads/second, forever),
  the 2s window sweep took one `CGWindowListCopyWindowInfo` snapshot
  *per app* and re-read role/subrole for windows already in the element
  cache, and an app the OS could not name re-issued two linear
  NSWorkspace scans on every bar publish. Each shared answer is now
  resolved once at its natural owner and shared: app-hidden once per
  pid (`windows_are_hidden` batch), the level snapshot once per poll
  batch, classification exactly once per window id (the element cache
  keeps the class it first won — first-classification-wins now has a
  single enforcing point), and a failed label resolution is a
  timestamped verdict retried after 30s instead of every publish. No
  behavioral rule changed: Listing judgment, the AX blackout, level
  gating at birth and every park/funnel are untouched — on an idle
  8-app desktop the sweeps go from ~40–80 AX mach RPCs/s plus 8 CG
  snapshots per 2s to roughly half the RPCs and one snapshot, and a
  wedged app's 250ms-timeout stalls hit fewer reads per tick.

- **Typed settings no longer kill the keybind table.** The keybind
  scrape walks the whole config file; a typed value at the top level
  (`gap_outer = 5`, `restricted_apps = [...]`) hard-errored the parse
  and silently replaced every custom keybind with defaults behind a
  misleading warning. Non-string values are skipped now — a real
  keybind mistake (`alt-h = "bogus-action"`) still errors.

- **Placement memory: manual workspace moves survive a WM restart.**
  Every tileable window's home is captured at quit as a durable record —
  bundle + title → workspace *name* (WindowId and pid are deliberately
  not part of the identity: both die with the process / are app-level).
  Restore-time routing consults the record once per window, *before*
  config routing — the record is what the user did, the config list is
  what the app is — and a hit is consumed once so two identically-titled
  windows don't inherit each other's home. Misses (retitle, rename,
  unidentifiable window) fall through to config routing exactly as
  before, so nothing loses more than it keeps. The new `window_title`
  adapter seam backs the title half of the identity.

- **Restack fix: a member of a hidden workspace is offscreen — at every
  routing, not just the first switch.** The initial hide pass ran inside
  `new()` while every tree was still empty, so windows routed after it
  (bootstrap poll, sweep, new windows of routed apps, manual moves to a
  hidden workspace) kept whatever position macOS had them in — floating
  visibly over the active workspace until the next switch. Both add
  funnels now take the same hide placement a switch would give them
  (`hide_window_in_workspace`); reveal funnels are deliberately
  untouched (a deminimized window must stay where the user is looking).

- **Keybindings: no arrow keys, resize on alt-ctrl-shift-hjkl.** All
  default arrow-chord bindings are gone (`alt-arrows` focus,
  `alt-ctrl-arrows` focus-display, `alt-ctrl-shift-arrows`
  move-to-display, `alt-shift-arrows` resize): option-arrow is macOS text
  editing (word/line jump) and the WM must not steal it. Resizing is
  `alt-ctrl-shift-h/j/k/l`; focus-display moved to `alt-ctrl-h/j/k/l`;
  move-window-to-display now rides `alt-cmd-h/j/k/l`. New regression test
  asserts no arrow keycode is bound under any modifier combination.

- **Homebrew distribution dropped (deferred).** The tap-bump workflow
  (`.github/workflows/homebrew-bump.yml`) and the stale in-repo
  `Formula/pengwm.rb` are gone; the decision is recorded in ADR-0004
  because the bump automation had never once completed a cycle (the
  tap stayed at v0.6.0 through v0.6.1 and v0.6.2, which shipped via the
  curl installer). Installs are the curl one-liner / `./install.sh`,
  kept current by `pengwm update`. Pre-existing Homebrew Cellar copies
  are grandfathered: the one-copy policy still accepts them and they
  update in place; nothing existing breaks. Re-adding brew later means
  restoring the bump workflow, setting the PAT secret, and catching the
  formula up in one PR — the ADR records how.

## v0.6.2 — Ask-before-update & remembered skips (2026-10-12)

- **`pengwm update` now asks before installing.** Once the release check
  finds a strictly newer release it prints what it found and asks
  `Install PengWM vX now? [y/N]` — the default is No, so answering
  anything else (or closing stdin) keeps you on your current edition,
  reported as a success. The question is worth asking because every
  update costs one Accessibility re-grant (ADR-0001); scripts and the
  menubar's `Update now…` row pass `--yes` to skip the prompt — the
  menu click is itself the consent.
- **The release check is one module, not two drifting copies.** Fetch,
  tag parsing, and version comparison moved out of `pengwm-daemon/src/cli.rs`
  and `pengwm-menubar/src/update_check.rs` into `pengwm_core::release`,
  which answers `check(current)` in one shape: `UpdateAvailable`,
  `UpToDate`, or `Failed`. Both callers previously disagreed on the
  edge case of an equal-version-but-different-tag release (one reported
  an update, one didn't); the unified rule is *strictly newer numeric
  core only* — a re-published same-version release is never an update.

- **The menubar asks once per release, and remembers the answer.** Next
  to "Update now…" the menu now offers "Skip this version": one click
  records the declined tag in `$PENGWM_HOME/skip-update` and the rows
  vanish — across menubar restarts, because `$PENGWM_HOME` is the layout
  seam. When a different, newer release appears the ask re-arms. The
  watcher's first check reads the file, so a user who declined v0.7.0 is
  not re-nagged on every menu open. `pengwm update` never consults the
  skip: an explicit command always offers.
- **`pengwm_home()` moved to core.** `$PENGWM_HOME` (default `~/.pengwm`)
  is the layout seam the whole repo shares, so its resolution now lives
  in `pengwm_core::home` (the daemon's one-copy policy re-exports it);
  the menubar uses the same seam for the skip file instead of a private
  copy of the env logic.

## v0.6.1 — Untracked windows & AX hardening (2026-10-11)

- **A rogue `rm` of a socket path no longer ghost-locks the daemon's
  IPC.** Each server's accept loop (command socket, bar push socket)
  runs a per-tick socket-identity check: the bounded path's `(dev, ino)`
  is compared against the identity captured at bind time, and a missing
  or foreign file is logged loudly — including whether a live peer
  answers on it — and rebound, with the fresh listener swapped into the
  accept loop. Previously the listener survived on an unlinked vnode and
  every CLI connect hit `ECONNREFUSED` while the WM kept tiling (the
  ghost-daemon state); now CLI reachability recovers within one poll.
  The bind-first contract is unchanged: a live daemon still can never be
  stolen at startup. (`socket_guard.rs` owns the contract; `bind_first`
  is now one implementation shared by both servers.)

- **A closed display can no longer leave the tiling wedged.** All display
  topology healing collapsed into `DisplaySet::sync` — one pass that diffs
  the *live* display list against the workspace pool: dead seats leave the
  active map, orphaned workspaces remap to primary with fresh geometry, a
  newly live output is seated with the first hidden workspace, and every
  workspace on a live output self-heals its geometry. The three
  `Monitor{Added,Removed,Resized}` handlers are now hints that trigger it,
  and the 2s tick sweep runs it first — so a dropped or out-of-order
  hotplug event (an AirPlay tear-down emits no clean RemoveFlag) heals
  within one sweep instead of leaving stale geometry that the misplaced
  sweep re-asserted every 2s. Hidden workspaces on a healed display are
  re-parked at fresh coordinates; the layout-write cache drops its
  "already applied" evidence on any topology change (`clear_topology`,
  same reasoning as `clear_on_wake`). Session restore seats outputs
  through the same pass (`sync_with`): a session saved on one display no
  longer claims a boot-time output shows workspace 0 while workspace 0's
  geometry stays on the old display.

- **Fullscreen windows now leave the tiling tree.** A window entering
  native fullscreen is *parked*: it leaves its tree slot (siblings reflow
  around the freed space) while its workspace index is remembered — no
  more refused-geometry write storms (`kAXErrorFailure` retries / pin
  backoff against a window macOS owns). On unfullscreen it reveals back
  through the same funnel as an un-hidden window, retiled at its
  remembered workspace (overflowing to the next workspace with room when
  the home is full). Detection is a `AXFullScreen` attribute probe — no
  dedicated AX notification exists — on three paths: the
  focused-window-changed fast path, any refused/failed layout write (the
  probe answers "fullscreen or just zoomed?" for the pin backoff), and a
  per-tick exit probe of the parked set (≈1s worst-case unfullscreen
  latency). Parked-fullscreen windows are exempt from the listing-diff
  sweep (the app still lists its own fullscreen window) and the exit
  probe is suppressed during the wake blackout (a blacked-out AX reports
  "not fullscreen" wrongly — same "zero listing is no judgment" rule as
  the hidden reconcile). Hide-while-fullscreen upgrades the parking
  reason: the hidden flow owns the reveal afterwards. Popups (dialogs,
  restricted apps, `AXFloatingWindow`) are exempt from parking entirely.
  New config: `[windows] fullscreen = "park" | "tile"` (default `"park"`;
  `"tile"` is the pre-change behavior).
- **Store vocabulary: the hidden map is now a parking map.** `HiddenEntry`
  → `ParkedEntry { idx, popup, reason }` with `ParkReason::Hide |
  Fullscreen`; one parking map, one reveal funnel, two reasons. The
  `pending_for_reconcile` reveal set counts `Hide`-reason entries only —
  fullscreen exits are owned by the probe, never the hidden predicate.

## v0.6.0 — Bare binaries

- **Distribution: bare binaries, no `.app` bundle (ADR-0001).** PengWM
  installs to `$PENGWM_HOME/bin` (default `~/.pengwm/bin`) with `pengwm` /
  `pengwm-menubar` symlinks on PATH and the same launchd LaunchAgent; the
  v0.5.x `PengWM.app` layout is retired (install.sh migrates in place,
  removing old bundles). One artifact per arch (flat `.tar.gz` + `.sha256`);
  Homebrew moves to a real formula (cask tombstoned by the bump workflow);
  the one-copy policy (`location.rs`) is restated against `$PENGWM_HOME`
  plus Homebrew Cellar paths. Accepted, documented cost: releases stay
  ad-hoc signed, so **every update costs one Accessibility re-grant** —
  the same cost the ad-hoc bundle already paid per update. The bundle's
  LaunchServices/`lsregister` attribution gotcha and the Spotlight
  fake-app issue are gone with it. The menubar is unchanged and now
  locates `pengwm update` next to itself instead of a hardcoded bundle
  path.
- **Firefox Developer Edition now routes to Browsing by default.** It is a
  separate app (bundle id `org.mozilla.firefoxdeveloperedition`, display name
  "Firefox Developer Edition") and neither identifier was in the default
  Browsing assignment, so its windows fell through to the active workspace —
  typically Development after a daemon restart. Both identifiers joined the
  default list; a regression test pins either-match routes to Browsing.
- **Fix: closing a window no longer takes ~10s (or forever) to re-tile when its
  destroyed notification is missed.** Under a Wake-resync fix, the write-path
  gone grace was 10s everywhere — and since there was no active liveness
  probe, a closed window whose `kAXUIElementDestroyed` never arrived (1Password
  exiting, a Preview window opened from Finder, a stale ref failing CFEqual)
  stranded a dead tile member until some unrelated event triggered a layout,
  then paid the 10s on top. Untracking the dead window is now event-driven and
  fast: the 2s sweep already polls every running app, so each pid's listing is
  diffed against its tracked windows and any tracked window its own app no
  longer lists is untracked through the normal destroyed path (re-tile in the
  same pass). Two judgment rules keep the fast path safe: a pid whose poll
  returns **zero** windows is never judged (that is the post-wake blackout
  signature, not a mass close), and the whole untrack is suppressed while a
  wake resync is pending. The write-path grace itself became wake-scoped —
  250ms in normal operation, 10s only while the resync is pending — and a
  destroyed notification for an element we cannot map to a window id now
  probes the pid it reports instead of dropping a warning, so the
  CFEqual-mismatch failure mode untracks immediately too. Close-to-retile
  latency in every missed-notification case drops from "unbounded + 10s" to
  one sweep cycle (~2s).
- **Quitting the menubar now quits the whole app — and stays quit.** The
  Quit item (renamed **Quit PengWM**) sends `Command::Quit` and terminates;
  the daemon deregisters its LaunchAgent job (`launchctl bootout`) during
  clean shutdown, because on current macOS `KeepAlive { SuccessfulExit =
  false }` still respawns the job after a clean exit 0 — quit looked like a
  no-op with the daemon reappearing seconds later. A failed Quit IPC (daemon
  wedged or gone) escalates instead of leaving a survivor icon: bootout the
  job, `killall -TERM pengwm`, then `killall -KILL` after a short grace.
  The menubar's IPC client also bounds its wait for the daemon's reply (3s
  read timeout) so a stalled daemon cannot freeze the Quit flow on the main
  thread. Restart afterwards with `open /Applications/PengWM.app` (or any
  login); crashes still auto-respawn via the agent.
- **Socket servers bind first, probe only on `Address already in use`.**
  `remove_file` + `bind` could never be race-safe: anything that unlinked a
  live daemon's socket file (a rival start racing the guard, an external
  cleanup) left the WM running on an unlinked vnode — healthy window
  management, every CLI call refused. Now `bind` on a live socket fails with
  `EADDRINUSE`, the probe distinguishes a live daemon (exit cleanly) from a
  stale file of a crashed one (safe to remove and rebind), and the single-
  instance guard remains as the early friendly exit.
- **Fix: a second daemon can no longer silently steal the IPC socket.**
  Both UDS servers used to `remove_file` + `bind` unconditionally, so a
  daemon opened twice (Spotlight double-click on a stray copy, manual run
  beside the LaunchAgent) rebound the sockets under the first one: two WMs
  tiled at once and `pengwm` CLI commands landed on the wrong generation —
  the "it has access but never works" failure. The daemon now probes the
  command socket before binding (probe-then-bind) and exits cleanly with a
  "already running" message when a live daemon answers; a stale socket file
  from a crashed daemon still rebinds fine. The menubar holds an instance
  lock so an orphan icon can't stack next to the respawned one.
- **Fix: Accessibility grant could never apply to the launchd daemon after
  an update.** Replacing `PengWM.app` on disk orphans the bundle's
  LaunchServices registration, and TCC cannot attribute an unregistered
  bundle — `AXIsProcessTrusted()` failed under launchd while the same
  binary launched by hand was trusted (System Settings showed the grant;
  the daemon disagreed). `install.sh` now runs `lsregister -f` on the
  installed bundle; ad-hoc re-signs per update still require one fresh
  grant click, but after that the grant actually sticks.
- **Spotlight hygiene:** the repo's committed Info.plist template moved from
  `packaging/PengWM.app` to `packaging/app-template` (Spotlight indexes any
  `.app`-shaped folder it finds — a template with no executables surfaced as
  a fake third PengWM in searches). Opening a stray copy is now harmless
  anyway: the single-instance guard above makes it exit immediately.
- **Fix: windows stopped being tiled after any transient AX miss.** v0.5.1
  shrank the layout writer's `GONE_GRACE` from 10s to 1s, mislabeled as a
  "layout tracking delay". `GONE_GRACE` is the window's *death* grace — how
  long a window stays tracked after the OS stops listing it. Post-wake AX
  blackouts and busy Chromium/Gecko apps answer nothing for seconds, so with
  a 1s grace a live window missed once at the wrong moment got untracked
  permanently: it silently fell out of tiling. Restored to 10s (real closes
  never wait on it — they arrive via the destroyed notification).
- **The egui status bar (`pengwm-bar`) is removed**; the menu-bar icon
  (`pengwm-menubar`) is the only UI surface. Dropped: the `pengwm-bar` crate,
  the `[bar]` config table, `BarReserve` reservation machinery, the
  `toggle-bar` command/bind (`alt-b`), and the `pengwm toggle-bar` CLI
  subcommand. The daemon now excludes only the menubar child, `pengwm quit`
  sends an explicit `Exit` to the menubar (it terminates immediately instead
  of lingering 10s), and the daemon→menubar push channel is unchanged.

## v0.5.1 — PengWM.app

PengWM now ships as a proper macOS app bundle instead of loose binaries.

- **`PengWM.app`:** installed to `/Applications` (or `~/Applications` when
  not writable), shows in Launchpad/Spotlight, ad-hoc signed with the igloo
  penguin icon, `LSUIElement` (no Dock icon — the WM's UI surfaces are the
  bar and menubar). Bundle id `com.pengwm.daemon`, same as the LaunchAgent
  label.
- **install.sh revamp:** installs the bundle via `ditto` (preserves code
  signatures), symlinks the `pengwm` CLI into the prefix, and the
  LaunchAgent runs the bundle daemon directly. Releases older than the
  bundle fall back to the legacy flat layout; `--no-app` opts out, and
  `--app-dir` relocates the bundle. Uninstall script matches
  (`--app-dir`, removes shims).
- **Homebrew cask:** `brew tap penqguin/tap && brew install --cask pengwm`
  installs the bundle (`app` artifact + CLI `binary` shim). The legacy
  formula stays for the flat layout.
- **CI:** builds, signs and uploads `pengwm-app-<tag>-<target>.tar.gz` /
  `.zip` (+ sha256 sidecars) per arch, alongside the legacy flat artifacts.
- **Fix: `pengwm quit` stays quit.** The generated LaunchAgent used
  `KeepAlive = true`, so launchd instantly respawned the daemon after every
  clean exit — quitting looked like a no-op. The agent now uses
  `KeepAlive { SuccessfulExit = false }`: restart only on crash/non-zero
  exit, stay down after a clean `pengwm quit`.
- Layout tracking writes debounce 1s instead of 10s, so manual window
  moves settle faster.
- **CLI:** `pengwm --version`.

Also shipped in the v0.5.0 binaries (under-announced at the time):

- **Popups:** dialog, system-dialog and floating-panel windows (PiP,
  launcher panels, Chromium popups) are tracked on their workspace and
  rendered as centered overlays sized by `[windows] popup_ratio`
  (default 0.75). Placed once, freely draggable after; they hide with
  their workspace and are raised back on top on switch-back; they never
  count against `max_tiles` and never persist.
- **`restricted_apps` now works** (it was loaded but never consulted):
  every window of a listed bundle pops out as an overlay instead of
  tiling.

## v0.5 — i3-style multi-monitor

One global workspace pool shared across all monitors, replacing the old
per-monitor clone sets.

- **Global workspaces:** one tree per `[[workspaces]]` name (5 by default,
  not 5×N). Each workspace lives on exactly one monitor; each monitor
  shows exactly one workspace.
- **Swap-on-switch:** `workspace-N` (now global 1-based config order) pulls
  a workspace shown on another monitor onto the focused one, swapping the
  displaced workspace back.
- **Display moves:** `focus-display-*` always lands (bookkeeping-only when
  empty); `move-window-to-display-*` always lands, bypassing `max_tiles`;
  focus stays on move. Default binds `alt-ctrl-arrows` /
  `alt-ctrl-shift-arrows`.
- **`monitor` affinity is now an initial-output hint.** App routing lands
  in the global name-tree with no auto-pull; overflow spills to the next
  global workspace with room. Old sessions auto-migrate (first-name-wins);
  orphans restore onto primary.
- **Bar:** still primary-only, now with per-output active markers.
- **`autostart`** runs once per workspace regardless of hint.

Upgraders: after updating, `workspace-N` means something global
(`2` = Browsing everywhere). Clear a stale topology with
`pengwm clear-session`.
