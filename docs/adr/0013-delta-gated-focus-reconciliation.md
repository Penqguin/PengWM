# ADR-0013: Delta-gated focus reconciliation and passive click-intent observation

Status: Accepted

## Context

Click-focusing between applications on macOS failed intermittently before subsequent commands (for example clicking Ghostty → Firefox then running `MoveWindow`). Async notifications alone are structurally insufficient: `CGEventTap` intercepts keybinds at `kCGHeadInsertEventTap` ahead of `NSWorkspace` and `AXObserver` delivery, apps frequently omit `AXFocusedWindowChanged` when reactivated onto their already-main window, and clicking bare desktop wallpaper or an `Untracked` overlay produces no managed-window AX notification. However, reading live OS focus *unconditionally* on every command would clobber an explicit empty-output selection (where macOS still focuses a window on another display).

## Decision

1. **Delta-gated focus reconciliation** (`state::focus`): track the last observed OS `(frontmost pid, focused window)` privately inside `FocusState` (retiring `StateManager.frontmost_pid` and the unreachable PID fallback in `DisplaySet::active_workspace_idx`). Before window/workspace-acting commands (after refreshing the Native-Space gate and before refusing gated commands) and on the 2 s sweep, read live OS focus and run focus acceptance only when `(pid, wid)` actually changed or quiet settling is armed. Explicit empty-output selections and desktop clicks snapshot the current OS focus as the new baseline so an unchanged OS window elsewhere never hijacks the next command.
2. **Passive click-intent observation**: run a separate `kCGEventTapOptionListenOnly` left mouse-down tap on the existing `CFRunLoop` (zero new threads or dependencies) that forwards raw `(x, y)` coordinates with zero syscalls in the callback. `OsAdapter::classify_click` resolves coordinates via `CGWindowListCopyWindowInfo` into `Window`, `Desktop`, or ignored `SystemUi` (layer `>= 20` or self-PID), allowing genuine clicks to supersede 150 ms switch protection and select bare desktops while remaining fully unit-testable via `TestAdapter`.

## Consequences

- Move and workspace commands always act on the newly focused window even when pressed milliseconds after a click or when an app emits no AX focus notification, while empty-output selection stays intact.
- Cross-workspace `Untracked` overlays update `DisplaySet::focused_output` via their containing display without altering workspace tree focus, and hidden/parked bottom-edge strips remain ignored.
- Mouse input can never be stalled or swallowed by keybind dispatch because click observation is listen-only and separate from the active keydown tap.
