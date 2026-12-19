# ADR-0007: Native-Space gate — manage only each display's first desktop

Date: 2026-11-03
Status: Accepted (amended 2026-12-16)

## Context

PengWM assumed it owned the whole display: every tracked window is
tiled, hidden, raised and focused regardless of which macOS Space the
display is showing. Users routinely keep other desktops for full-screen
apps, personal work, or a "do not disturb" space — and on those Spaces
PengWM still moves windows, hides them, and answers keybinds for a
desktop the user is not looking at.

The requirement: the WM is functional on the **first desktop of every
display** and ignores every other native Space. With "Displays have
separate Spaces" (already a prerequisite), the gate must be per display:
display B on Desktop 1 stays fully managed while display A sits on
Desktop 2.

Native Spaces are invisible to the public APIs PengWM already uses:
`kCGWindowWorkspace` reads 0 for every window on modern macOS (confirmed
on this machine: 0/136 windows), and AX does not expose space
membership. The WindowServer's own per-display list is available through
SkyLight's read-only SPI — the same source yabai and AeroSpace use.

## Decision

### Gate model: display-level action freeze

While a display's current space is a **user desktop other than the first
user desktop** in that display's ordered space list, or a **native
fullscreen space** (`type 4`) — together called **Space limbo** — the WM
performs no OS-visible action on that display and keeps its Desktop-1
workspace locked on that display (single-monitor and multi-monitor alike).
The model keeps tracking windows (births, notifications, membership
bookkeeping, including `ParkReason::Fullscreen`) — only the writes are
suppressed:

- `apply_layout` computes targets and updates the drag hit-test rects,
  then returns before any `set_window_rect`.
- `hide_workspace` / `hide_window_in_workspace` queue the hide instead of
  writing it (the deferred-hide queue).
- `reveal_stack` / `raise_untracked_windows` skip the display.
- Misplaced, hidden-state, listing-omission, and fullscreen-exit
  reconciliation judgments skip windows homed to the display until it
  returns to Desktop 1 (their AX evidence is ambiguous across a Space
  transition).
- Commands acting on the display are refused (see below).
- `focus_window` is never called for it.

A membership filter (untrack windows when the user leaves) was rejected:
it would lose seats, re-route on return, and fight the hidden-member
shield. Actions, not membership, are gated.

### Anchor: first type-0 space per display

`SLSCopyManagedDisplaySpaces` returns per display: a `Display Identifier`
(UUID), ordered `Spaces` (each with `id64`, `type`), and the current
space. The anchor is the first space of type `0` (user desktop) in that
display's own list. Each display is compared independently, so the rule
works with separate Spaces and degrades naturally in span mode (each
display's current space is judged against its own list).

Native fullscreen (`type 4`) spaces enter **Space limbo** alongside
non-first user desktops (`type 0`); system (`type 2`, e.g. Mission Control)
spaces remain **exempt**. Fullscreen parking (`ParkReason::Fullscreen`)
still tracks model membership, while exit reconciliation defers revealing
windows homed to a gated display until it returns to Desktop 1. A display
missing from the snapshot is treated as allowed (fail open).

### Detector: read-only SkyLight, no SIP changes

`macos/spaces.rs` `dlopen`s SkyLight and resolves
`CGSMainConnectionID`, `SLSCopyManagedDisplaySpaces`,
`SLSSpaceGetType` and `CGDisplayGetDisplayIDFromUUID`. It only reads —
no injection, no code signing changes, no SIP disabling. If SkyLight or
any symbol is unavailable, the detector returns `None` and the state
layer fails open (all displays managed), logging once; it recovers
automatically if a later snapshot succeeds.

The snapshot is polled at most every 100 ms while any display is in Space
limbo or within a 1 s settle window following
`NSWorkspaceActiveSpaceDidChangeNotification`, and every 2 s while idle on
Desktop 1 (refined 2026-12-08 to eliminate unnecessary 10 Hz idle SkyLight
CF object churn); `NSWorkspaceActiveSpaceDidChangeNotification` and every
command still force an immediate refresh (a keybind right after a swipe
cannot wait for the poll). There is no debounce: enter limbo immediately,
leave (and resync) on the first answer that says first desktop.

### Return resync

Leaving limbo scopes the resync to that display: drain its deferred
hides, re-tile the workspace it shows, restore stacking, publish bar
state. No element-cache clear is needed (unlike wake): the AX refs were
never invalid, only unused. Deferred hides are also drained on every
snapshot for workspaces whose display changed while they waited (a
hotplug remap must not strand them); entries whose window moved,
was destroyed, or whose workspace became visible are dropped.

Entering limbo clears the drag state: an in-flight drag must not keep
swapping tiles on the desktop the user is leaving.

### Command refusal

The gate is per acting display:

- Commands that act on the focused workspace (`Focus`, `MoveWindow`,
  `Split`, moves to a workspace, `Close`, layout presets, magnify,
  resize) are refused when `focused_output` is in Space limbo.
- `Workspace` (`workspace-N`):
  - Hidden workspace requested while `focused_output` is in Space limbo →
    **refused** (never silently redirected to another display).
  - Workspace already visible on another managed display requested from a
    Space-limbo display → **allowed** (focus-only jump to that managed display).
  - Workspace sitting behind a Space-limbo display requested from a managed
    display → **refused** (stays locked on the Space-limbo display until it
    returns to Desktop 1).
  - Hidden workspace requested from a managed display → **allowed**, even
    if that hidden workspace was last shown on a now-limbo display (reseats
    onto the acting managed display).
- `MoveWindowToWorkspace` (`move-window-to-workspace-N`):
  - Source display must be managed, and any visible destination display must
    be managed.
  - Moving into any hidden workspace from a managed display is **allowed**,
    even if that hidden workspace was last shown on a now-limbo display
    (reseats onto the source display so the moved window hides immediately).
- Directional monitor commands (`FocusDisplay`, `MoveWindowToDisplay`):
  - Escaping from a Space-limbo display to a managed display is **allowed**;
    targeting a Space-limbo display is **refused**.
  - On 3+ monitors, directional monitor commands **skip over** Space-limbo
    displays to land on the next managed display in that direction.
- Global, model-only commands stay available: `SetGap*`, `ReloadConfig`,
  `RevealAll`, `QueryState`, `Quit`. Their OS writes still
  go through the gated write paths, so `RevealAll` reveals windows on
  allowed displays and defers the rest.
- Refused commands still ack the caller.

### Focus tracking and locked indicator

- Focusing a fullscreen-parked window (via click or `Cmd+Tab` / app
  activation) updates `focused_output` to that display, while hidden/minimized
  parks remain ignored and switch protection still blocks late notifications.
- Top-level hot-reloadable setting `locked_indicator` (bool, default
  `true`) controls optional UI feedback for Space-limbo displays (both
  `type 4` fullscreen and Desktop 2+ `type 0`), respecting `pill_enabled` and
  `[menubar] enabled` as master switches:
  - **Workspace pill:** flashes a monochrome locked pill
    (`"{number} · {name} · locked"`) on the locked display *only* when a
    `workspace-N` request is refused because of that locked display. Unrelated
    workspace switches on other managed displays stay quiet on locked
    displays, and non-workspace refused commands stay silent.
  - **Menubar dropdown:** shows a muted monochrome `locked` indicator on
    workspace rows currently locked on a Space-limbo display.

### Startup and scope

The gate is armed in `StateManager::new` **before** the initial
hide/layout pass, so starting the daemon while a display shows Desktop 2
does not tile or hide anything there. The gate itself is always on (no
config key to disable gating); `locked_indicator` only controls UI feedback.

## Rejected alternatives

- **Untrack memberships while away**: loses seats and placement, forces
  re-routing on return, and needs per-window space attribution (the
  detector answers per display, not per window).
- **Config knob**: the user's requirement is unconditional; an off switch
  only adds a state matrix to test.
- **Per-window `CGSCopySpacesForWindows` gating**: the per-display gate
  already satisfies "don't act while I'm on Desktop 2"; per-window
  attribution belongs to the rejected membership model.
- **Debounce before entering limbo**: a command in the debounce window
  would act on the wrong desktop. Immediate is safer.

## Consequences

- Keybinds, layout writes, hides, raises and focus calls are inert on
  non-first desktops; every first-desktop display remains fully managed.
- Windows created on a gated display are still discovered and routed
  (model bookkeeping); a window admitted to a hidden workspace there is
  hidden on return, not while away.
- Known limitation (accepted under the action-gate model): a *managed*
  window that lives on another native Space can still be focused from a
  first-desktop display and macOS may follow it to that Space; the WM
  then observes the display entering limbo and goes idle. Full per-window
  space ownership is the rejected model.
- The detector is private SPI. It is read-only and fails open; a future
  macOS that removes it degrades to the old "manage everything"
  behavior with one warning, not a crash.
- `docs/architecture.md` (Native-Space gate), `CONTEXT.md` (glossary),
  `docs/configuration.md` (`locked_indicator`, Native Spaces, Fullscreen),
  `docs/specs/0002-workspace-pill.md`,
  `docs/specs/0006-workspace-command-focus.md`, `docs/getting-started.md`,
  and `docs/troubleshooting.md` describe the behavior.

## Amendment (2026-12-16)

- **Native fullscreen Spaces (`type 4`) enter Space limbo:** Previously
  exempt, `type 4` fullscreen Spaces now gate the display identically to
  non-first user desktops (`type 0`) on single-monitor and multi-monitor
  setups alike. System Spaces (`type 2`) remain exempt. The Desktop-1
  workspace stays locked on the limbo display, OS writes and acting commands
  are frozen/refused, `ParkReason::Fullscreen` continues tracking membership,
  and fullscreen exit reconciliation skips windows homed to a gated display
  until it returns to Desktop 1.
- **Global-pool hidden-workspace gating:** From a managed display, pulling
  or moving into any hidden workspace is allowed even if that workspace was
  last shown on a now-limbo display (reseats onto the acting/source managed
  display). Requesting a hidden workspace from a Space-limbo
  `focused_output` is refused (never silently redirected), while jumping to a
  workspace visible on another managed display is allowed. Workspaces locked
  behind a Space-limbo display remain unreachable from other displays until
  that display returns to Desktop 1.
- **3+ monitor directional skipping:** `focus-display-*` and
  `move-window-to-display-*` allow escaping a Space-limbo display to a
  managed display, refuse targeting a Space-limbo display, and skip over
  intermediate Space-limbo displays to land on the next managed display in
  the requested direction.
- **`Cmd+Tab` fullscreen output tracking:** Focusing a fullscreen-parked
  window via click or `Cmd+Tab` / app activation updates `focused_output` to
  that display while hidden/minimized parks remain ignored and switch
  protection still blocks late notifications.
- **Locked indicator feedback (`locked_indicator = true`):** Added a
  top-level hot-reloadable setting (default `true`, respecting
  `pill_enabled` and `[menubar] enabled`) that flashes a monochrome
  `"{number} · {name} · locked"` pill only on a locked display when a
  `workspace-N` request is refused because of it, and marks locked
  workspace rows with a muted monochrome `locked` indicator in the menubar
  dropdown.

Refs: `macos/spaces.rs`, `state/space_gate.rs`, `state/tests/space_gate.rs`,
`native_space_snapshot_matches_active_displays` integration test.
