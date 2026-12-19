# Architecture

## Design

- **Pure/dirty split:** `pengwm-core` is pure Rust with no macOS dependencies
  — unit-testable on any platform. macOS FFI lives entirely in `pengwm-daemon`.
- **IPC:** CLI commands are sent over a Unix Domain Socket at `/tmp/pengwm.sock`
  as JSON serialized `Command` enums.
- **Single-threaded state:** In UI mode, `NSApplication.run()` drives the
  main thread with `AXObserver`, `CGEventTap`, and the 50 ms drain `NSTimer`
  scheduled on `kCFRunLoopCommonModes` / `NSRunLoopCommonModes`, calling
  `EventLoop::drain_and_tick()` to dispatch all macOS notifications, CLI
  commands, keybinds, and zero-thread config-file polls on one thread (with
  immediate main-queue wakeups via `dispatch_async_f`). Non-macOS and test
  targets use `EventLoop::run_sync()` / `macos::cf::run_loop_pump`.

## Event Flow

```
macOS Events (CommonModes) ──┐
CLI Commands (mpsc + wake) ──┼──▶ NSApplication.run() ──▶ StateManager ──▶ Workspace    ──▶ OsAdapter
event_tap ─▶ KeyDispatcher ──┘     (drain_and_tick)        │              .layout()      .set_window_rect
                                                           │              .all_windows() .hide_windows
                                                           ▼
                                                       UiHandle ──▶ macos::menubar / macos::hud
```

## Layered Interface

### 1. Workspace (pengwm-core)

Each `Workspace` owns an arena tree of windows. The tree structure is an
implementation detail — external code calls high-level methods:

```
StateManager
  │
  ├─ ws.layout(gap_inner, gap_outer)  →  HashMap<WindowId, Rect>
  │     Internally: applies outer gap, walks tree, adds gaps between
  │     siblings, converts to global coordinates. Monocle mode produces
  │     one fullscreen rect + offscreen rects for siblings.
  │
  └─ ws.all_windows()  →  Vec<WindowId>
        Window set to hide on workspace switch (StateManager batches them
        to OsAdapter::hide_windows).
```

The `Rect` values are in global coordinates — `StateManager` passes them
directly to `OsAdapter::set_window_rect` without further math.

### 2. OsAdapter (pengwm-daemon)

The trait seam between platform-independent state and macOS FFI, split in
two — window/display query + actuation vs observer lifecycle:

```rust
pub trait ObserverRegistry {
    fn attach_observer(&mut self, pid: i32);
    fn ensure_observer(&mut self, pid: i32);
    fn detach_observer(&mut self, pid: i32);
    fn observed_pids(&self) -> Vec<i32>;
    fn refresh_aged_observers(&mut self, older_than: Duration);
}
pub trait OsAdapter: ObserverRegistry {
    fn running_app_pids(&self) -> Vec<i32>;
    fn frontmost_pid(&self) -> Option<i32>;
    fn poll_windows_for_pids(&self, pids: &[i32]) -> Vec<(i32, WindowListing)>;
    fn probe_ax_ready(&self, pids: &[i32]) -> bool;
    fn focused_window_for_pid(&self, pid: i32) -> Option<WindowId>;
    fn active_displays(&self) -> Vec<DisplayInfo>;
    fn primary_display_id(&self) -> u32;
    fn set_window_rect(&self, window_id: WindowId, rect: Rect, top_edge_tile: bool) -> WriteOutcome;
    fn window_rect(&self, window_id: WindowId) -> Option<Rect>;
    fn window_kind(&self, window_id: WindowId) -> Option<WindowClass>;
    fn raise_window(&self, window_id: WindowId);
    fn close_window(&self, window_id: WindowId);
    fn hide_windows(&self, placements: &HashMap<WindowId, HidePlacement>);
    fn windows_are_hidden(&self, window_ids: &[WindowId]) -> HashMap<WindowId, bool>;
    fn app_bundle_id(&self, pid: i32) -> Option<String>;
    fn app_name(&self, pid: i32) -> Option<String>;
    /// Batched + memoized identity ask: bundle/name per pid against one
    /// NSWorkspace snapshot (see GLOSSARY "App identity").
    fn app_identities(&self, pids: &[i32]) -> HashMap<i32, AppIdentity>;
    fn classify_click(&self, x: f64, y: f64) -> ClickTarget;
}
```

Layout writes return a typed `WriteOutcome` (`Ok`, `Pinned`, `Drift`, `Gone`,
`Transient`) — the writer classifies, and `LayoutWriter` applies policy. Hidden
windows park position-only (never resized, so no app reflow): `HidePlacement`
is either the bottom-edge strip of the window's own monitor or far offscreen.

Discovery classifies instead of dropping: every window element gets a typed
`WindowClass` (`Standard`, `Dialog`, `SystemDialog`, `Floating`, `Sheet`,
`Unknown`). `Standard` tiles; the dialog/floating classes become
workspace-bound **popups** — tracked on their workspace, never tiled, each
rendered by `Workspace::layout()` as a centered overlay (the shared
`centered_overlay_rect`, also behind magnify) and raised back on top on
switch-back. `Sheet`/`Unknown` are dropped at the gate exactly as the old
`AXStandardWindow`-only check did. Windows of `restricted_apps` bundles are
forced into the popup fate by routing.

Two implementations:

- **MacOsAdapter** (prod) — owns unified `WindowObservation` (per-app
  observers with per-notification app-level dedupe/retry across 5 app
  notifications, idempotent missing-observer self-healing on activation and
  periodic polls, uniform 4-notification per-window enrollment, cached
  elements using `macos::cf::CFRef<AXUIElementRef>`, and `app_elements` memo
  shared with `focused_window_for_pid` and evicted via `observed_pids`/`forget_pid`),
  routes geometry writes through `macos::window_writer`
  (unified AX retry/wedge nudge, stale refresh, and CG grounding behind a
  narrow `WindowWriteBackend` seam), classifies passive click coordinates via
  `cg_window_level::classify_click_at`, and owns per-instance
  `DisplayGeometryTracker` state for AppKit/top-band insets without process
  globals. `macos::cf` consolidates `CFRef<P>` RAII ownership, string interning,
  zero-retain borrowed CF accessors, and `run_loop_pump`. Observer callbacks
  populate the element cache on `WindowCreated` (`CFRef::from_get` + insert)
  and evict on `WindowDestroyed` (`retire_window` → drop).
  Hot-path operations like `set_window_rect` are O(1) cache lookups instead
  of O(n) AX element scans. `with_callback` (taking
  `Box<dyn Fn(DaemonEvent) + Send>`) is an inherent constructor, not part of
  the trait.
- **TestAdapter** (tests) — in-memory implementation sharing cells with a
  `TestHandle` (`inject_window`, `inject_window_kind`, `set_fault`,
  `displace`, `rect`, `raised`, …), no FFI required.

### 3. StateManager

Thin coordinator split by responsibility (`state/mod.rs` construction +
layout/hide coordination, `lifecycle.rs` window/app lifecycle, `commands.rs`
`Command` dispatch, private `membership.rs` membership transitions and
placement execution, private `focus.rs` focus timing and acceptance,
`drag.rs` pointer-grounded `DragState` and lock-free `PointerDragSignal`,
`blackout.rs` private three-phase `WakeState` + recovery/judgment gates +
unified topology heal, `reconcile.rs` tick path, `layout_writer.rs` write
execution and policy across `OsAdapter`, `space_gate.rs` private `SpaceGate`,
and private `persistence.rs` `SessionPersistence` owning placement seatbelt,
session persistence, and live recovery):

```
event → StateManager → mutate Workspace → call .layout()
                                       → call LayoutWriter / OsAdapter
```

StateManager does not know about `NodeId`, `Arena`, or monitor geometry.
It orchestrates at the level of intents: "window created", "focus right",
"switch workspace". Deep supporting modules own their state:
`DisplaySet` (workspace ↔ output assignment + routing), `WindowStore`
(wid↔pid↔hidden), `DragState` (pointer-grounded drag-to-swap gesture +
`PointerDragSignal` seam), `LayoutWriter` (write/sweep execution,
`DisplacementCheck`, and policy maps), `WakeState` (three-phase
`Normal`/`Pending`/`Settling` wake policy and deferred fullscreen probes),
`SpaceGate` (limbo set, deferred hides, two-tier poll throttle), and
`SessionPersistence` (placement seatbelt, live recovery, and throttled session writes).

The membership module executes admission, transfer, Park/return, and removal
synchronously. It concentrates capture-before-removal, placement intent,
seatbelt/cache/deferred-hide bookkeeping, and placement ordering. Workspace
remains the membership owner; WindowStore retains routing verdict and Park
authority. Callers select intent/destinations and retain command-specific
focus and menubar publication. Layout can still promote pending windows or
trigger removal; no transition queue or second membership record is added.

The focus module owns quiet work, switch protection, delta-gated OS focus
reconciliation, click-focus classification, and settled focus memory in private
`FocusState` (ADR-0013). Its intent-based operations execute immediate/settled
acceptance using one explicit instant per decision. `on_mouse_clicked_with_gen_at`
issues a single `OsAdapter::classify_click(x, y)` hit-test and shares the
resulting `ClickTarget` with `DragState` (`on_mouse_clicked_classified`) so
focus and **Click intent** never duplicate WindowServer queries. Workspace retains its
remembered window; `DisplaySet` retains focused output (`active_workspace_idx`
uses `focused_output` directly with deterministic fallback, and `StateManager`
carries no `frontmost_pid` field). A successful workspace selection installs
150 ms of output protection scoped against `switch_previous_windows`, while a
genuine activation, OS delta, or mouse click on another visible window or
desktop supersedes it. External focus notifications and activations arm a
250 ms quiet re-read (preserved across overlapping switch protection until it
expires). Window/workspace-acting commands reconcile live `(frontmost_pid,
focused_window)` against `last_observed_os_focus` before Space-gate refusal,
and the 2 s sweep runs the same delta-gated check; explicit empty-output and
desktop selections snapshot OS focus as the baseline so unchanged OS focus
elsewhere never steals focus back. Cross-workspace `Untracked`/popped-out
overlays update `focused_output` via their containing display, and wake
recovery keeps pending quiet work armed while refreshing the baseline on commit.
See [the focus timing spec](specs/0005-focus-timing.md) and
[the multi-display focus spec](specs/0006-workspace-command-focus.md).

### 4. Drag-to-swap (`state/drag.rs`)

`DragState` pairs a lock-free `PointerDragSignal` (shared as
`Arc<PointerDragSignal>` with `ClickTap` on the main `CFRunLoop`) with private
`PointerPress` and `ActiveDrag` state so `WindowMoved` notifications can never
trigger synthetic tile swaps or **SnapBack** writes during wake blackouts,
animation settling, or programmatic moves:

- **Fail-closed pointer grounding:** `PointerDragSignal` defaults to
  `tap_available = false`, enables only while `ClickTap` is registered, assigns
  a monotonic `generation` per `LeftMouseDown`, emits `MouseDragStarted(gen)` at
  most once per press (`Pressed -> Dragging`), and resets on `LeftMouseUp` or
  tap disablement/drop (`MouseDragCancelled`).
- **Move eligibility:** `on_window_moved_at` always calls
  `LayoutWriter::note_displaced` first (preserving Space-return resync), then
  delegates to `handle_window_moved_for_drag`, which arms only when
  `may_judge_ax`, `DisplacementCheck::past_grace` (beyond `DISPLACE_GRACE`),
  matching live `PointerDragSignal`, visible/non-gated/non-magnified workspace
  membership, and positional displacement beyond `LAYOUT_EPSILON` all hold.
- **Guarded swap and SnapBack:** `advance_drag_at` runs every tick, revalidates
  wake judgment, workspace eligibility, live `PointerDragSignal`, and live
  `OsAdapter::window_rect` overlap before committing a 2 s hold swap (marking
  that press `consumed` until the next press), and runs guarded **SnapBack** on
  the bound workspace on early release (`on_mouse_released_at`), lost release,
  or 500 ms idle. Scoped cancellations clear drags on wake, topology heal,
  display Space limbo, config/gap reloads, workspace layout commands, slot
  admission, and member detachment.

## Tree

Windows are stored in an ID-based arena tree (`HashMap<NodeId, Node>`).
Splits are n-ary (3+ children in one split direction). Redundant splits
(parent and child with the same direction) are automatically flattened.

## Workspace Pool (i3-style)

There is one global set of named workspaces, shared across all monitors.
Each workspace is assigned to exactly one monitor at a time and each
monitor shows exactly one workspace. `DisplaySet` owns the assignment
(`active: monitor → workspace`), an explicit focused-output cell, and the
routing policy; the `Vec<Workspace>` itself stays on `StateManager`.

- **Switch** (`workspace-N`, global 1-based config order): a switch to a
  workspace shown on another monitor moves *focus* there (focus-only,
  v0.6.10 `SwitchDecision::focus_only`); it does not swap workspaces.
- **Topology changes** (monitor add/remove/resize, wake handshake, learned
  band / inset drift): reseat and relayout only — never re-home members
  or wipe the visible arrangement (ADR-0006). Manual moves survive.
- **Focus/move across monitors** (`focus-display-*`,
  `move-window-to-display-*`): focus always lands (bookkeeping-only when
  empty); moves always land, waiting as overlays when full. Focus stays on move.
- **Monitor add/remove**: the new output shows the first hidden workspace
  (else pulls the first, swapping); removed outputs' workspaces move to
  primary. Both flow through one answer/execute funnel (`TopologySync`),
  so hide + layout + bar publish stay with `StateManager`.
- **New windows** use the workspace focused at discovery by default. Optional
  app routing establishes an explicit home. Capacity (`max_tiles`, default 4)
  limits tiles. Pending windows remain owned overlays in `Workspace.pending`.
- **Traveling overflow** carries on explicit workspace selections until it
  tiles. Ordinary monitor focus leaves it on its current monitor. Home-bound
  overlays retain their home through switches, minimize, app hide, and fullscreen.
  `Workspace::fill_slots` allocates by kind and opening order. The daemon's
  `state/membership.rs` coordinates admission, carry, and promotion through the
  existing hide/layout seams. `WindowStore` preserves pending intent while parked.
- **Restart recovery** uses `Session.live_windows`, separately from diagnostic
  bundle/title placements. `SessionPersistence` in `state/persistence.rs`
  restores homes and opening order when current boot, process lifetime,
  WindowId/PID, and a unique readable AXIdentifier match. Unverifiable records
  use fresh routing. Snapshot capture uses cached identity and covers all
  members, independently of the seatbelt cap.

Hidden workspaces are emulated — `StateManager` sends their `all_owned()`
to `OsAdapter::hide_windows`, which parks them position-only (bottom-edge
strip of their own monitor by default, far offscreen if configured).

## Native-Space gate

PengWM manages only each display's **first user desktop** (ADR-0007).
macOS Spaces are per display, so the gate is per display: display A in
**Space limbo** is frozen while display B on Desktop 1 stays fully managed.
Single-monitor setups follow the same freeze/lock rules when entering Space
limbo.

- **Detector:** `macos/spaces.rs` reads SkyLight's
  `SLSCopyManagedDisplaySpaces` (read-only SPI; no SIP changes). A display
  enters **Space limbo** when its current space is a non-first type-`0`
  desktop or a native fullscreen space (`type 4`). System (`type 2`, e.g.
  Mission Control) spaces remain exempt. Detector unavailable → fail open,
  log once.
- **Action gate, not membership filter:** `apply_layout`, hide placements,
  raises, focus calls and acting commands are suppressed on a gated display
  and its Desktop-1 workspace stays locked there; windows stay tracked and
  routed (including `ParkReason::Fullscreen`) so the model is intact on
  return.
- **Command gating & global pool:**
  - `workspace-N` refuses hidden-workspace requests when `focused_output` is
    in Space limbo (never silently redirects) and refuses switching to a
    workspace locked behind a Space-limbo display; it allows focus-only
    jumps from a limbo display to a workspace visible on another managed
    display, and allows pulling any hidden workspace onto a managed display
    (even if last shown on a now-limbo display, reseating it).
  - `move-window-to-workspace-N` requires a managed source display and a
    managed visible destination display, while allowing moves from a managed
    display into any hidden workspace (reseating onto the source display so
    the moved window hides immediately).
  - Directional monitor commands (`focus-display-*`,
    `move-window-to-display-*`) allow escaping a limbo display to a managed
    display, refuse targeting a limbo display, and skip over intermediate
    limbo displays on 3+ monitors to land on the next managed display in
    that direction.
- **Deferred hides:** a hide that cannot be written is queued by window +
  workspace; the return resync drains it before re-tiling. Stale entries
  (moved/destroyed/visible workspace) are dropped.
- **Cadence:** Two-tier poll throttle — 100 ms while any display is in Space
  limbo or within the 1 s post-`NSWorkspaceActiveSpaceDidChangeNotification`
  settle window, and 2 s idle safety-net cadence while every display rests on
  Desktop 1 — forced immediately by `ActiveSpaceDidChange` and by every
  command. Entering limbo cancels drags only on the entering display
  (`cancel_drag_for_display`, preserving drags on other first-desktop
  displays); leaving runs a scoped resync.
- **Judgment shields & focus tracking:** listing-omission untracks,
  misplaced sweeps, hidden-state reconciles, and fullscreen exit reconciles
  skip windows homed to a gated display until it returns to Desktop 1; their
  AX evidence is ambiguous across a Space transition. Focusing a
  fullscreen-parked window (via click or `Cmd+Tab` / app activation) still
  updates `focused_output` to that display (while hidden/minimized parks
  remain ignored and switch protection still blocks late notifications).
- **Locked indicator:** when `locked_indicator = true` (default,
  hot-reloadable), a `workspace-N` request refused due to a Space-limbo
  display flashes a monochrome locked pill (`"{number} · {name} · locked"`)
  only on that locked display (respecting `pill_enabled`, leaving unrelated
  switches on other displays quiet on locked displays, and keeping
  non-workspace refused commands silent), and the menubar dropdown shows a
  muted monochrome `locked` indicator on locked workspace rows (respecting
  `[menubar] enabled`).

## Data Flow

```
CLI:  pengwm focus left
        ──▶ clap parse (thin adapter)
        ──▶ Command::Focus { direction: Left }
        ──▶ serde_json::to_string
        ──▶ UnixStream::connect("/tmp/pengwm.sock")
        ──▶ write JSON bytes

Daemon: CFSocket (thread 0 CFRunLoop, non-blocking, 64 KiB cap)
        ──▶ accept / read bytes (5 s idle timeout, max 32 clients)
        ──▶ serde_json::from_slice<Command>
        ──▶ StateManager::on_command(cmd, reply_slot)
        ──▶ mutate Workspace tree
        ──▶ workspace.layout(gap_inner, gap_outer) → HashMap<WindowId, Rect>
        ──▶ LayoutWriter::apply (reads uncached actuals, calls os.set_window_rect)
        ──▶ handle fullscreen probes / expired gone untracks
        ──▶ write JSON DaemonResponse & close client fd
```

Every command source feeds the same `Command` vocabulary. The CLI parses clap
subcommands; the keybind surface parses action strings (`Command::parse_action`)
for the TOML config. At startup, `config::loader::resolve()` runs once — reading
and parsing the TOML in a single pass (`RawConfig`) to yield resolved `Settings`
and `KeybindConfig`, constructing a single shared `Arc<Mutex<KeyDispatcher>>`
passed through `EventLoop` into `StateManager` and `macos::event_tap`
(`StateManager::reload_config` updates it via atomic `reload`). `ConfigWatcher`
(`config::watcher`) polls `std::fs::metadata` stamps directly from `EventLoop::pump`
(500ms idle cadence, 100ms settle window, zero background threads) to trigger live
reloads. `macos::event_tap` runs both the active keydown tap (`EventTap`) and
the separate passive `ListenOnly` left mouse-down/drag/up tap (`ClickTap`) on
the shared `CFRunLoop` (zero new threads; `ClickTap` performs no WindowServer
or AX queries in its callback, updating the lock-free `PointerDragSignal` and
forwarding `MouseClicked(x, y, gen)`, one-shot `MouseDragStarted(gen)`,
`MouseReleased(gen)`, and `MouseDragCancelled` via nonblocking `try_send` +
main-loop wake, with automatic tap re-enablement on OS timeout). It delegates every keydown to `KeyDispatcher::on_keydown` (prefix
arming/timeout, modifier masking, `SYSTEM_SAFE_SHORTCUTS` bypass, direct
chords, and `!Command::is_repeatable()` autorepeat swallowing). The reply slot
is nullable — only the IPC client gets one; keybinds and the config watcher
send `DaemonEvent::Command(cmd, None)`, so they never allocate a throwaway
response channel.

## Layout-Write Policy

`LayoutWriter` executes reads, writes, and misplaced sweeps directly across
`OsAdapter` using explicit `Instant` timing and caller-supplied gone grace.
Every `set_window_rect` returns a `WriteOutcome` and `LayoutWriter` decides
what it means: skip-if-unchanged (no redundant AX writes), read-before-write
claiming, post-write grace inspection (`note_displaced` returns
`DisplacementCheck { past_grace }` before invalidating `applied_rects`), gone
grace (250 ms normal / 10 s during `Pending` and `Settling` wake phases; any
answering readback resets the timer), and pinned-write backoff (a window whose
readbacks stop converging, e.g. a busy Firefox, is left alone for 15s after
3 strikes and silenced at 5 strikes until its target changes). Refused or
drifting writes emit `LayoutEffects::probe_fullscreen`, which `StateManager`
probes immediately in `Normal` phase or queues into `WakeState` during wake
protection.

## Wake Resync

`SystemWoke` immediately cancels active drags (`cancel_drag`) and **arms**
`WakeState` into `Pending` — AX answers nothing (`NoAnswer`) for seconds after
wake, and resyncing into the blackout would mark every live window gone.
`on_tick` probes every 500 ms via `OsAdapter::probe_ax_ready` (non-mutating
readiness check) **before** attaching observers (`attach_observer`) or polling
PIDs (`poll_windows_for_pids`), committing once an app answers with non-empty
windows or at a 20 s deadline regardless (clearing `LayoutWriter`, running
unified topology healing while retaining workspace pills, batching `App
identity` discovery, refreshing the focus baseline, and re-tiling visible
workspaces). Committing transitions `WakeState` into a 10 s **Wake settle**
window (`Settling`) before returning to `Normal`:

| Phase | Duration / Exit | `may_recover` | `may_judge_ax` | Gone grace | Behavior |
|-------|-----------------|---------------|----------------|------------|----------|
| `Normal` | Steady state | `true` | `true` | 250 ms | Full discovery, sweeps, AX judgments, drag-to-swap, immediate fullscreen probes |
| `Pending` | 500 ms probes up to 20 s deadline | `false` | `false` | 10 s | Recovery sweeps and AX judgments sit out the **AX blackout**; drag cancelled on arm |
| `Settling` | 10 s post-commit (`WAKE_GONE_GRACE`) | `true` | `false` | 10 s | Recovery & layout writes run; unreadable elements, hidden/fullscreen reconciles, drags, and deferred fullscreen probes wait until settle expires |

Any fullscreen entry probe triggered during `Pending` or `Settling` queues in
`WakeState` and drains in deterministic sorted `WindowId` order on the first
tick after `Settling` ends.

## Crate Layout

| Crate | Deps | Purpose |
|-------|------|---------|
| `pengwm-core` | log, serde, serde_json | Types, layout math, workspace logic |
| `pengwm-daemon` | core, clap (minimal), toml, env_logger (minimal), libc, accessibility-sys, block2 + objc2* (trimmed features, macOS) | Single `pengwm` binary: daemon, CLI parser, thread-0 UDS IPC, in-process menubar & workspace pills |

## Menubar & Workspace Pills

Per [ADR-0011](adr/0011-single-process-menubar-and-pills.md) and [ADR-0012](adr/0012-cpu-drawn-pills-and-headless-fast-path.md), `pengwm` chooses between two startup-selected runtime modes on macOS:

- **UI mode** (`[menubar] enabled = true` or `pill_enabled = true` at startup): the `NSStatusItem` menubar (`macos::menubar`) and transient workspace pills (`macos::hud`) run **in-process** on `pengwm`'s `NSApplication.run()` main thread (`[menubar].enabled` and `pill_enabled` hot-toggle live on `reload-config`; self-PID excluded in `EventLoop::assemble` so pill windows are never tiled).
- **Headless mode** (`[menubar] enabled = false` and `pill_enabled = false` at startup): runs `CFRunLoopRunInMode` without creating `NSApplication`, a status item or pill windows. `NSWorkspace` observers still receive app lifecycle events. Enabling menubar or pills from Headless mode requires restarting `pengwm`.

On macOS, the daemon re-executes once with `MallocSpaceEfficient=1` unless
the caller already set the variable. This lets libmalloc see the setting at
process startup for manual launches and existing LaunchAgents alike. The
daemon strips its own default from child commands. CLI commands bypass this
step. See [the release measurements](adr/0012-cpu-drawn-pills-and-headless-fast-path.md#follow-up-daemon-allocation-and-headless-startup).

```
StateManager ── UiHandle ──▶ macos::menubar (NSStatusItem + CPU-drawn panel)
                   │           └─ switchWorkspace / quitPengwm ──▶ DaemonEvent::Command ──▶ mpsc + wake
                   └────────▶ macos::hud (HudSlot + dispatch_async_f + one-shot expiry NSTimer)
```

- **Menu responsiveness (UI mode):** `AXObserver`, `CGEventTap`, and the daemon
  drain timer run on `kCFRunLoopCommonModes` / `NSRunLoopCommonModes`, so tiling,
  keybinds, and IPC keep running even while the menu is open.
- **Resident degraded Accessibility mode:** When untrusted at startup, `pengwm`
  stays resident and polls trust every 1 s in both modes, activating
  automatically once granted (and showing `"PengWM needs Accessibility ⚠"` in
  the menubar when enabled in UI mode).
- **Icon & update check:** The status item draws a 14×14 template 2×2 grid via
  `NSBezierPath` (no SF Symbols/`CoreSVG`), and `update_check` schedules its
  6-hour cadence on thread 0 only while `menubar.enabled` is `true`, spawning a
  short-lived ephemeral worker for `/usr/bin/curl` when due (zero idle threads,
  and disabling the menubar stops future checks).
- **CPU-drawn workspace pills:** `HudPanels` uses a plain, non-layer-backed
  `NSView` (`drawRect:` + `NSBezierPath` dark translucent rounded capsule +
  subtle hairline border — no `NSVisualEffectView` or `setWantsLayer(true)`,
  avoiding `AGXMetalG16X` Metal driver loading) with
  `setReleasedWhenClosed(false)` and closes/orders out windows on hide so no
  backing store lingers while idle; `NSScreen::screens()` stays fresh on
  hotplug via `NSApplication.run()` +
  `NSApplicationDidChangeScreenParametersNotification`. When
  `locked_indicator = true`, `macos::hud` also renders monochrome locked
  pills on Space-limbo displays for refused `workspace-N` requests, and
  `macos::menubar` shows a muted monochrome `locked` indicator on locked
  workspace rows.

