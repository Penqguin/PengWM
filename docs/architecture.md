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
`blackout.rs` private `WakeState` + blackout judgment gate + unified
topology heal, `reconcile.rs` tick path, `layout_writer.rs` write execution
and policy across `OsAdapter`, `space_gate.rs` private `SpaceGate`, and
private `persistence.rs` `SessionPersistence` owning placement seatbelt,
session persistence, and live recovery):

```
event → StateManager → mutate Workspace → call .layout()
                                       → call LayoutWriter / OsAdapter
```

StateManager does not know about `NodeId`, `Arena`, or monitor geometry.
It orchestrates at the level of intents: "window created", "focus right",
"switch workspace". Narrow supporting modules own their state:
`DisplaySet` (workspace ↔ output assignment + routing), `WindowStore`
(wid↔pid↔hidden), `DragState` (drag-to-swap gesture), `LayoutWriter`
(write/sweep execution and policy maps), `WakeState` (wake probe/settle state),
`SpaceGate` (limbo set, deferred hides, 100 ms poll throttle), and
`SessionPersistence` (placement seatbelt, live recovery, and throttled session writes).

The membership module executes admission, transfer, Park/return, and removal
synchronously. It concentrates capture-before-removal, placement intent,
seatbelt/cache/deferred-hide bookkeeping, and placement ordering. Workspace
remains the membership owner; WindowStore retains routing verdict and Park
authority. Callers select intent/destinations and retain command-specific
focus and menubar publication. Layout can still promote pending windows or
trigger removal; no transition queue or second membership record is added.

The focus module owns quiet work, switch protection, delta-gated OS focus
reconciliation, passive click intent, and settled focus memory in private
`FocusState` (ADR-0013). Its intent-based operations execute immediate/settled
acceptance using one explicit instant per decision. Workspace retains its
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
judgment retains pending quiet work while refreshing the baseline on commit.
See [the focus timing spec](specs/0005-focus-timing.md) and
[the multi-display focus spec](specs/0006-workspace-command-focus.md).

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
macOS Spaces are per display, so the gate is per display: display A on
Desktop 2 is idle while display B on Desktop 1 stays fully managed.

- **Detector:** `macos/spaces.rs` reads SkyLight's
  `SLSCopyManagedDisplaySpaces` (read-only SPI; no SIP changes). A display
  is gated when its current space is type `0` and is not the first type-`0`
  space in that display's ordered list. Fullscreen (`4`) and system (`2`)
  spaces are exempt. Detector unavailable → fail open, log once.
- **Action gate, not membership filter:** `apply_layout`, hide placements,
  raises, focus calls and commands are suppressed on a gated display;
  windows stay tracked and routed so the model is intact on return.
- **Deferred hides:** a hide that cannot be written is queued by window +
  workspace; the return resync drains it before re-tiling. Stale entries
  (moved/destroyed/visible workspace) are dropped.
- **Cadence:** 100 ms tick poll, forced by
  `NSWorkspaceActiveSpaceDidChangeNotification` and by every command.
  Entering limbo clears drag state; leaving runs a scoped resync.
- **Judgment shields:** listing-omission untracks, misplaced sweeps and
  hidden-state reconciles skip windows homed to a gated display; their
  AX evidence is ambiguous across a Space transition.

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
the separate passive `ListenOnly` left mouse-down tap (`ClickTap`) on the
shared `CFRunLoop` (zero new threads; `ClickTap` forwards raw `(x, y)`
coordinates with no syscalls in its callback). It delegates every keydown to `KeyDispatcher::on_keydown` (prefix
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
claiming, gone grace (250 ms normal / 10 s while wake resync is pending; any
answering readback resets the timer), and pinned-write backoff (a window whose
readbacks stop converging, e.g. a busy Firefox, is left alone for 15s after
3 strikes and silenced at 5 strikes until its target changes).

## Wake Resync

`SystemWoke` only **arms** `WakeState` — AX answers nothing for seconds after
wake, and resyncing into the blackout would mark every live window gone.
`on_tick` re-probes every 500ms and commits (re-attach observers, run unified
topology heal while retaining workspace pills, batch `App identity` for new
windows, clear `LayoutWriter`, re-tile visible workspaces) once a poll returns
windows, or at a 20s deadline regardless, opening a 10s post-commit settle
window for unreadable elements.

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
  `NSApplicationDidChangeScreenParametersNotification`.

