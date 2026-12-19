# Workspace command focus across displays

Status: Implemented in daemon focus reconciliation (`state::focus`, `ADR-0013`); interactive physical dual-display verification remains a macOS session check.

## Behavior

The **focused output** determines the **current workspace** and where a
workspace-relative keybind starts. Each display keeps its own visible
workspace. A focus change does not move windows or swap visible workspaces.

- An ordinary click on a window or desktop background selects that output for
  the next workspace-relative keybind, whether the window is managed or
  untracked. This applies in both directions between primary and additional
  displays, including immediately after a workspace switch.
- A confirmed window focus change also selects the window's output without a
  click, for example after `Cmd+Tab`. The pointer position is irrelevant in
  this case. This includes fullscreen-parked windows (`ParkReason::Fullscreen`):
  focusing a fullscreen-parked window via click or `Cmd+Tab` / app activation
  updates `focused_output` to that display, while hidden/minimized parks remain
  ignored and switch protection still blocks late notifications.
- Hovering, finishing a drag, or clicking the Dock or menu bar does not select
  an output by itself. If an action in system UI actually changes window focus,
  that focus change still counts.
- A newer user click or confirmed focus change supersedes an explicit PengWM
  selection. Late notifications from the previous selection do not. Selecting
  an empty output remains valid even while the OS still focuses an old window
  elsewhere; that unchanged OS focus is not a new focus change.
- If the selected output is in **Space limbo** (a non-first native desktop or a
  native fullscreen Space under [ADR-0007](../adr/0007-native-space-gate.md)),
  refuse commands that would act there. Never fall back or silently redirect a
  hidden-workspace request from a Space-limbo `focused_output` to another
  display. A `workspace-N` shortcut whose target is already visible on a
  managed display still jumps focus there (even from a Space-limbo display),
  and directional monitor commands (`focus-display-*`,
  `move-window-to-display-*`) can escape a Space-limbo display or skip over
  Space-limbo displays on 3+ monitor setups.

## Limits

Click intent is separate from window focus. A missing Accessibility focus
result does not prove a desktop click, and the pointer's position at keybind
time does not prove intent. Observe eligible clicks without intercepting them.
When neither the click nor the focus change reliably identifies an output,
retain the last reliable selection. Untracked windows remain untracked, and
stale focus from a hidden/minimized-parked window or hidden workspace must not
reveal it.

The [existing focus timing spec](0005-focus-timing.md) documents protection
against delayed notifications. Preserve that protection without letting it
block newer user intent or require waiting through the quiet period before
using the next keybind.

## Acceptance checks

- On two physical displays, show workspace 2 on the primary display and
  workspace 6 on the other. Click a window on workspace 2 and immediately
  select a hidden workspace. It opens on the primary display; workspace 6
  stays put. Repeat in reverse and with same-app and different-app windows.
- With real input, repeat with a desktop click, an untracked window click,
  and a keyboard focus change while the pointer remains on the other display.
  Verify hover, drag completion, and system UI clicks alone do not retarget.
- Exercise the first keybind after a click during switch protection, a late
  notification from the previous selection, explicit selection of an empty
  output, and a click on a gated display. Verify no workspace-relative action
  leaks to the other display.

Injected focus notifications can cover decision logic but cannot establish
actual click delivery or ordering.

## Native baseline

On the running development daemon, the built-in display showed workspace 1
and Sidecar showed workspace 6. Posted mouse events changed the macOS frontmost
app from the Sidecar window's owner to the built-in window's owner, while
PengWM's status still reported workspace 6 as current about a second later.
This reproduces the stale command origin, not the cause. The follow-up test
of the hidden workspace switch was inconclusive because the live workspace
arrangement changed between steps. Verify both directions and the actual
workspace switch on a freshly built daemon with focus tracing enabled.
