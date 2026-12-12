# ADR-0012: CPU-drawn workspace pills and headless fast-path

Date: 2026-12-04
Status: Accepted
Revises: [ADR-0011](0011-single-process-menubar-and-pills.md) (replaces `NSVisualEffectView` pills with CPU-drawn capsules and skips `NSApplication.run()` when all UI is disabled at startup).

## Context

Live macOS memory profiling (`footprint` and `heap -s`) of the post-ADR-0011 single-process `pengwm` release binary (`ac30a2c`, 2.03 MB binary) revealed two distinct AppKit memory costs:

1. **Vibrancy/layer-backed pills load the Apple GPU Metal stack permanently:** Flashing a transient workspace pill backed by `NSVisualEffectView` (`NSVisualEffectMaterial::HUDWindow`) + `setWantsLayer(true)` triggers process-lifetime `AGXMetalG16X` (Apple GPU Metal driver), 491 Swift classes (`Swift Metadata` ~480 KB), and `libobjc`/CoreUI material state (~12 MB) that `window.close()` never unloads — leaving idle `pengwm` at ~19.7 MB `phys_footprint` (9 threads).
2. **Unconditional `NSApplication.run()` taxes zero-UI setups:** Even when a user disables both the menubar (`[menubar] enabled = false`) and workspace pills (`pill_enabled = false`), initializing `NSApplication.run()` + `NSMenu` + HUD observers pays the full AppKit UI memory floor instead of the ~7.2 MB `CFRunLoopRunInMode` floor.

## Decision

1. **Unconditional CPU-drawn workspace pills (`pengwm-daemon/src/macos/hud.rs`):**
   - Replace `NSVisualEffectView` and `setWantsLayer(true)` with a plain, non-layer-backed `NSView` subclass (`drawRect:` + `NSBezierPath`) rendering a dark translucent rounded capsule (`rgba(28, 28, 30, 0.88)` fill, `1 pt` subtle white hairline border at `14%` alpha, `9 pt` corner radius, `hasShadow = false`) with the existing monospaced `NSTextField` label.
   - Keep the focused-monitor accent strictly in the label color (pure white vs. 65% white) per [Spec 0002](../specs/0002-workspace-pill.md), with no additional styling config flags.
   - Drop the `NSVisualEffectView` feature from `pengwm-daemon/Cargo.toml`.

2. **Startup-selected **Headless mode** vs. **UI mode** (`pengwm-daemon/src/main.rs`):**
   - Formalize two runtime modes in [GLOSSARY.md](../../GLOSSARY.md) and [CONTEXT.md](../../CONTEXT.md):
     - **UI mode** (`menubar.enabled = true || pill_enabled = true` at startup): runs `NSApplication.run()` on `NSRunLoopCommonModes` as established in ADR-0011. (Reserve *menubar-disabled* for `menubar.enabled = false` when pills are still enabled.)
     - **Headless mode** (`menubar.enabled = false && pill_enabled = false` at startup): skips `NSApplication.run()`, `macos::menubar`, and `macos::hud`, pumping the daemon directly on `CFRunLoopRunInMode` with immediate run-loop wakeup on IPC/signals so `phys_footprint` stays at the ~7.2 MB floor.
   - **Startup-selected reload policy:** While in **Headless mode**, `reload-config` applies all non-UI settings normally and returns `DaemonResponse::Ack`, but suppresses pill emission and logs a warning (plus stderr notice) if `menubar.enabled` or `pill_enabled` flips to `true`, noting that a daemon restart is required to enter **UI mode**. Live toggling within **UI mode** is unchanged.
   - **Resident degraded Accessibility mode in Headless mode:** When `is_process_trusted()` is false at startup in **Headless mode**, prompt once via `request_trusted_access()`, print instructions to stderr, and stay resident polling trust every 1 s (honoring `SIGINT`/`SIGTERM` cleanly) until granted rather than exiting after 120 s (which would trigger a `launchd` `KeepAlive` respawn/re-prompt loop).

## Considered Options

- **Config flag to keep `NSVisualEffectView` vibrancy:** Rejected — a 500 ms transient flash does not justify carrying a permanent ~12 MB GPU/Swift driver footprint or maintaining two HUD renderers, and Spec 0002 explicitly avoids styling knobs.
- **Lazy mid-run upgrade from Headless mode to `NSApplication.run()` on reload:** Rejected — migrating a live `EventLoop`, `CGEventTap`, signal/wake hooks, and `NSApplication` bootstrap mid-flight adds lifecycle complexity for a rare config transition; restarting `pengwm` is fast and preserves session state.
- **120 s Accessibility timeout + `exit(1)` in Headless mode:** Rejected — under ADR-0001's LaunchAgent (`KeepAlive` on non-zero exit), exiting `1` causes `launchd` to respawn and re-open System Settings every 2 minutes.

## Measured Results

Live macOS 27.2.1 (ARM64) `footprint` and `heap -s` measurements on the `target/release/pengwm` binary (`~2.05 MiB`):

| Mode / State | `phys_footprint` (peak) | Threads | Swift classes (`Swift Metadata` dirty) | `IOAccelerator` (dirty) | Live malloc heap |
| --- | ---: | ---: | --- | ---: | ---: |
| UI mode — before ADR-0012 (`ac30a2c`, `NSVisualEffectView`) | 19.7 MB | 9 | 491 (480 KB) | Metal stack active | — |
| UI mode — after ADR-0012 (CPU-drawn pill + menubar) | **13.2 MB** (13.8 MB) | **6** | **219** (0 B) | 80 KB | 4.32 MB (31,560 nodes) |
| Headless mode — active (tiling + `CGEventTap` keybinds) | **6.7 MB** (6.7 MB / 6865 KB) | **7** | **134** (0 B) | **0 B** | 1.18 MB (9,795 nodes) |
| Headless mode — waiting on Accessibility (`CFRunLoopRunInMode`) | **6.0 MB** (6.0 MB / 6129 KB) | **6** | **131** (0 B) | **0 B** | 1.04 MB (7,015 nodes) |

- UI mode drops **6.5 MB (-33%)** `phys_footprint`, 3 threads, and 272 Swift classes; `AGXMetalG16X`'s `metallib` remains a clean read-only mapping (`0 B` dirty) with no active Metal/vibrancy backing-store heap.
- Active Headless mode runs at **6.7 MB** (`6849 KB`, **-13.0 MB / -66%** vs. pre-ADR-0012 UI mode) with `0 B` `IOAccelerator` / `CoreAnimation` / `CG Image` and full `CGEventTap` keybind + workspace switching responsiveness; degraded Accessibility wait exits cleanly on `SIGTERM` in ~20 ms via `RunLoopWaker`.

## Consequences

- **Lower UI-mode footprint:** Flashing workspace pills no longer loads `AGXMetalG16X` or Liquid Glass/SwiftUI material frameworks into `pengwm`.
- **True ~7.2 MB Headless mode:** Users who disable both `[menubar] enabled` and `pill_enabled` avoid `NSApplication.run()` UI overhead completely.
- **Restart required to leave Headless mode:** Enabling menubar or pills after starting in Headless mode requires restarting `pengwm`; toggling them within UI mode remains live.
- **Validation:** Requires `cargo test`, `cargo fmt --check`, `cargo clippy`, and live macOS `footprint` verification in both UI mode (after flashing pills) and Headless mode.

## Follow-up: Draw pill text in the capsule view

The capsule now measures and draws its attributed label directly. The view
exposes the label as static text to Accessibility. A pills-only test across
three fresh launches on macOS 27.2.1 recorded 12.26–12.50 MB lifetime peaks
after the change, compared with 12.42–12.52 MB before it. Closing the pill
removes its window, while the process still settles at about 12 MB after use.

## Follow-up: Daemon allocation and Headless startup

The macOS daemon now requests space-efficient allocation before libmalloc
initializes. A single exec preserves launchd supervision and works with
existing installations. An explicit `MallocSpaceEfficient` value wins.
PengWM removes its injected setting and marker from child commands, including
workspace autostart and updates. If exec fails, startup continues with the
original allocator. The CLI does not re-execute.

Headless mode no longer creates an accessory `NSApplication` or synthesizes
a launch notification. The CF run loop delivers `NSWorkspace` events directly.
A temporary GUI app launched in the background and exited during a live test.
The daemon received both events with the expected PID and continued to serve
IPC and handle shutdown.

On macOS 27.2.1 (ARM64), fresh release launches with six managed windows
across eight workspaces gave the following readings in decimal KB. The
initial sample followed IPC readiness by one second. The peak came from
`proc_pid_rusage` after ten requests to select the current workspace and
a 900 ms settle interval.

| Run | Cold idle | Warm idle | Lifetime peak |
| --- | ---: | ---: | ---: |
| Headless, previous build with allocator setting 0 | 7,389 | 7,406 | 7,422 |
| Headless, previous build with setting 1 | 5,505 | 5,554 | 5,554 |
| Headless, revised startup | 4,702 | 4,702 | 4,719 |
| Headless, revised startup plus app lifecycle events and debug logging | 4,833 | 4,915 | 4,948 |
| Pills only, revised startup | 6,505 | 8,766 | 9,110 |

The Headless goals are 5,000 KB idle and 6,000 KB peak. Pills alone target
7,000 KB idle and 10,000 KB peak. The warm pills reading exceeds the idle
goal. Each row is one run. Sleep, display hotplug and extended workloads
can produce different peaks.
