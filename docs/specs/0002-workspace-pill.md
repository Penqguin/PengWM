# Workspace pill reimplementation

Status: Implemented, 2026-11-04; interactive macOS validation pending.

## Settled requirements

- Identify the destination workspace after explicit workspace switching.
- Retain the previous pill's appearance; the user liked it when it worked.
- Prioritize reliability, including placement after monitor unplug/replug and
  avoiding focus theft.
- Exclude monitor-focus notifications, manual recall, and prefix-key indication.
- Show pills on both monitors when switching to a workspace visible on the other
  monitor; highlight the monitor gaining focus.
- Requesting the already-focused workspace flashes confirmation as well.
- Keep the previous 500 ms duration. Rapid switches immediately replace labels
  and restart the duration, without queued pills or animations.
- Validate hotplug placement, latest labels during rapid switching, automatic
  dismissal, and preservation of keyboard focus.
- On each explicit workspace request, show each managed monitor's current
  workspace and highlight only the destination monitor. This applies to one,
  two, or more monitors and to empty destination workspaces.
- Respect the native-Space gate in [ADR-0007](../adr/0007-native-space-gate.md):
  displays in Space limbo (Desktop 2+ or native fullscreen `type 4`) receive
  no regular workspace pills during unrelated switches, and non-workspace
  refused commands stay silent. When top-level `locked_indicator = true`
  (default, hot-reloadable, respecting `pill_enabled`), a `workspace-N`
  request refused because of a Space-limbo display flashes a monochrome locked
  pill (`"{number} · {name} · locked"`) only on that locked display.
  Background workspace changes do not trigger pills.
- Restore reloadable enable/disable and duration settings, defaulting to enabled
  and 500 ms. Keep the previous appearance without additional styling settings.

## Rendering and lifecycle

> **Note ([ADR-0011](../adr/0011-single-process-menubar-and-pills.md), revised by [ADR-0012](../adr/0012-cpu-drawn-pills-and-headless-fast-path.md)):**
> Pill rendering runs in-process inside `pengwm` (`pengwm-daemon/src/macos/hud.rs`)
> in **UI mode** (`NSApplication.run()`, keeping `NSScreen::screens()` fresh on
> hotplug via `NSApplicationDidChangeScreenParametersNotification`), using a
> plain non-layer-backed CPU-drawn `NSView` (`drawRect:` + `NSBezierPath` dark
> translucent rounded capsule + subtle hairline border, avoiding `NSVisualEffectView`
> and `AGXMetalG16X` GPU driver loading) with `setReleasedWhenClosed(false)` and
> close-on-hide backing-store release via coalesced main-queue drains and a single
> one-shot expiry `NSTimer`. When both `[menubar] enabled` and `pill_enabled` are
> `false` at startup, `pengwm` runs in **Headless mode** (`CFRunLoopRunInMode`)
> and enabling pills requires a daemon restart.

The daemon determines workspace labels and the destination from the resulting
workspace state, and renders click-through, non-activating pills in-process on
its AppKit main thread using `NSApplication.run()`.

`DisplaySet::plan_switch` returns `None` for an already-active workspace, so
the command path must distinguish a valid confirmation request from an invalid
or refused request before relying on the switch decision to trigger a flash.

Treat each flash as transient delivery, separate from cached workspace state.
Never replay a flash after a client reconnects. The renderer owns local expiry
so losing the daemon connection cannot leave pills stuck. A newer flash replaces
the previous labels and deadline; old expiry work must not hide a newer flash.

Disconnecting a monitor removes its pill. Reconnecting a monitor
does not trigger a flash; wait for the next explicit workspace request. Unaffected
displays keep their existing pills and deadlines. A display
entering an excluded native desktop or fullscreen Space loses its pill without
flashing other displays. Disabling `pill_enabled` dismisses visible pills
immediately; disabling `locked_indicator` suppresses only the refused-switch
locked pills while keeping normal workspace pills enabled.

Match displays by stable display identity using current geometry. Never silently
place an unmatched display's pill on the primary monitor. Validate positioning
on replugged monitors, mixed scaling, and monitors above or left of the primary.

## Validation required before completion

- Focused tests for explicit switching, already-active confirmation,
  already-visible destinations, multi-monitor labels/highlighting, excluded
  displays, and absence of flashes for background changes.
- Lifecycle coverage for replacement/expiry races, reconnect without replay,
  disconnection cleanup, and configuration reload.
- Run `cargo test` and `cargo fmt --check` after Rust changes.
- Interactive macOS validation: rapid switching, empty workspaces, monitor
  unplug/replug, mixed scaling and monitor arrangement, native-Space exclusion,
  correct centering, dismissal, and preserved keyboard focus.
  Build success alone does not establish correct window behavior.

## Evidence

The retired design is recorded in `0001-workspace-hud.md`. Historical commit
`882877b` moved rendering into the menubar process because daemon-side AppKit
screen information became stale after hotplug. This is a constraint to investigate
and validate, not proof that restoring the old implementation fixes the bugs.

Current workspace commands focus the destination display when the requested
workspace is already visible elsewhere. They do not automatically swap it onto
the originating display.

## Scope boundary

This spec supersedes the retired HUD spec for the workspace pill only. It does
not restore the persistent bar, monitor-focus notifications, manual recall, or
prefix-key indication.
