# ADR-0011: Single-process menubar and workspace pills

Date: 2026-12-04
Status: Accepted (revised by [ADR-0012](0012-cpu-drawn-pills-and-headless-fast-path.md))
Revises: [ADR-0001](0001-bare-binary-distribution.md) (two executables -> one bare binary `pengwm`) and supersedes commit `882877b`'s separate-process pill renderer.

## Context

`pengwm` shipped as two separate executables: `pengwm` (daemon + CLI) and `pengwm-menubar` (an AppKit `NSStatusItem` + transient workspace pill renderer communicating with the daemon over a second Unix Domain Socket at `/tmp/pengwm-bar.sock`).

Two observations showed that the split was paying unnecessary memory and complexity costs:

1. **Irreducible per-process AppKit floor:** A separate `pengwm-menubar` AppKit process incurs an ~8–13 MB per-process macOS AppKit / `dyld` / `libobjc` memory floor (measured at 13–19 MB live via `footprint`), even while idle. Meanwhile, `pengwm` already links AppKit and initializes `NSApplication` (`NSApplicationActivationPolicy::Accessory`) on its main thread for `NSWorkspace` and display notifications.
2. **Stale `NSScreen::screens()` was a run-loop bug, not a process-boundary requirement:** Commit `882877b` moved workspace pills from the daemon into `pengwm-menubar` only because the daemon pumped a raw `CFRunLoopRunInMode` (`run_loop_pump`) rather than `NSApplication.run()`. Without `NSApplication.run()`, AppKit never processed its internal display-change lifecycle, leaving `NSScreen::screens()` stale after monitor hotplug. Running `NSApplication.run()` on the daemon's main thread eliminates that root cause directly.

## Decision

Fold the menu-bar status item, menu UI, workspace pills, and update check into the single `pengwm` executable (`pengwm-daemon`) and delete the separate `pengwm-menubar` process:

- **Main loop (`NSApplication.run()` + `CommonModes`):** On macOS, `pengwm` enters `NSApplication.run()` with `NSApplicationActivationPolicy::Accessory`. `AXObserver` sources (`macos::ax_observer`), the `CGEventTap` source (`macos::event_tap`), the 50 ms `EventLoop::drain_and_tick` `NSTimer`, the one-shot pill expiry `NSTimer`, and the Accessibility trust poll `NSTimer` are all registered on `kCFRunLoopCommonModes` / `NSRunLoopCommonModes` so keybinds, window events, and timers continue running while the `NSMenu` is open (`NSEventTrackingRunLoopMode`). Background producers (`ipc_server`, signal handler) wake the main queue immediately via `dispatch_async_f` (`wake_main_loop`).
- **In-process UI seam (`UiHandle`):** `pengwm-daemon/src/ui.rs` replaces `bar_server.rs` and `/tmp/pengwm-bar.sock`. `StateManager` pushes `UiEvent::Bar(BarMessage)` (`State`, `Pill`, `PillRetain`, `PillHide`) and `UiEvent::SetMenubarEnabled(bool)` synchronously into the UI handle; menu actions (`switchWorkspace:`, `quitPengwm:`) dispatch `DaemonEvent::Command` directly into the daemon's `mpsc` channel with zero UDS hop.
- **Minimal AppKit menubar (`macos::menubar`):** Renders a 14×14 template 2×2 grid icon via `NSBezierPath` (no SF Symbols or `CoreSVG` dependency) and rebuilds the `NSMenu` lazily in `menuWillOpen:`. `[menubar] enabled` is hot-toggled live on `reload-config` via `UiHandle::set_menubar_enabled`.
- **Event-driven workspace pills (`macos::hud`):** Preserves Spec 0002's click-through, non-activating `NSVisualEffectView` (`NSVisualEffectMaterial::HUDWindow`) capsule appearance. Updates coalesce into `HudSlot` via `dispatch_async_f` with a single one-shot expiry `NSTimer` (0 Hz while idle), `NSApplicationDidChangeScreenParametersNotification` + live `NSScreen::screens()` matching, `setReleasedWhenClosed(false)` on `HudWindow`, and `orderOut` + `close` on hide so WindowServer/vibrancy backing stores are released when no pill is visible.
- **Self-PID exclusion:** `EventLoop::assemble` seeds `excluded_pids` with `std::process::id()` so `StateManager` never observes, tracks, or tiles `pengwm`'s own transient pill windows.
- **Resident degraded Accessibility mode:** When `is_process_trusted()` is false at startup, `pengwm` still runs `NSApplication.run()`, displays `"PengWM needs Accessibility ⚠"` in the menubar (deep-linking System Settings → Privacy & Security → Accessibility), polls trust every 1 s, and activates the full daemon runtime automatically once permission is granted.
- **Lazy update check:** `pengwm-daemon/src/update_check.rs` starts its 6-hour background thread (`Once`) only when `menubar.enabled` is `true`, so headless configurations pay zero threads and zero network checks.
- **Retire two-process machinery:** Delete the `pengwm-menubar` crate, `pengwm-daemon/src/bar_server.rs`, `BarSender`, `BAR_SOCKET_PATH`, and `/tmp/pengwm-bar.sock`.

## Consequences

- **One binary, lower memory and disk footprint:** Eliminates the entire second AppKit process (saving its ~8–13 MB base / 13–19 MB live footprint), drops the `bar_server` thread and `/tmp/pengwm-bar.sock`, and ships one bare executable (`pengwm`, ~2.0 MB release vs ~4.5 MB prior combined).
- **Spec 0002 preserved:** Workspace pills keep their frosted-glass appearance, click-through behavior, and multi-monitor centering while shedding idle backing-store memory via close-on-hide.
- **Better ADR-0001 ad-hoc re-grant UX:** After an ad-hoc-signed update invalidates an Accessibility grant, the LaunchAgent keeps `pengwm` resident in the menubar with a one-click Accessibility Settings item and auto-activates as soon as the user re-enables the toggle.
- **Upgrade hygiene & validation:** `install.sh` actively removes legacy `pengwm-menubar` binaries/symlinks and stops any stale `pengwm-menubar` process on upgrade. Interactive macOS validation remains required for hotplug pill placement and menu-open keybind/window responsiveness under `NSApplication.run()`.
