# ADR-0014: Thread-0 runtime collapse and release binary trim

Date: 2026-12-07
Status: Accepted
Extends: [ADR-0011](0011-single-process-menubar-and-pills.md), [ADR-0012](0012-cpu-drawn-pills-and-headless-fast-path.md)

## Context

After ADR-0011 and ADR-0012 folded the menubar and workspace pills into one process and added **Headless mode**, every macOS event producer (`AXObserver`, `CGEventTap`, `ClickTap`, `NSWorkspace`, `CGDisplayRegisterReconfigurationCallback`, `ConfigWatcher`, menubar, HUD) already executed on thread 0's `CFRunLoop`. Yet four non-macOS/background subsystems still spawned persistent OS threads and pulled heavy crates into the 2.1 MB release binary:

1. **Threaded UDS IPC (`ipc_server.rs`):** A permanent accept thread polled `poll(2)` every 250 ms (4 Hz idle wakeups + `lstat` via `SocketGuard::tick`), spawned a new OS thread per CLI command (bounded by `tokio::sync::Semaphore(32)`), allocated a `tokio::sync::mpsc::channel(1)` per command, and read client payloads into an unbounded `Vec<u8>`.
2. **Signal & async crates (`tokio`, `ctrlc`):** Zero `.await` expressions existed in the workspace — `tokio` (`sync` only) was used solely for synchronous channels and one semaphore, while `ctrlc` pulled `dispatch2` + `nix` and spawned a permanent background signal thread.
3. **Permanent `update-check` & `autostart` reaper threads:** `update_check::ensure_started` spawned a permanent thread sleeping 6 hours forever (never stopping if `[menubar] enabled` was toggled off), and `bootstrap::maybe_autostart` spawned one permanent thread per `autostart` command solely to call `child.wait()`.
4. **Startup/callback ObjC autorelease gaps:** Thread-0 startup (`run_ui`, `run_headless`), the Headless trust-wait pump, `menubar::sync_enabled_on_main`, and `cg_display::refresh_appkit_screen_list` lacked enclosing `autoreleasepool` scopes, retaining startup/hotplug temporaries indefinitely.
5. **Release binary bloat:** Unwind tables (`__eh_frame`, `__gcc_except_tab`, `__unwind_info` = 258.5 KB) shipped despite zero `catch_unwind` calls; `env_logger`'s `humantime` feature pulled `jiff` (7.2 MB rlib) solely for debug log timestamps; `clap` defaults pulled 7 color/suggestion crates; `anyhow` had only 4 internal call sites; and `core-foundation` wrapped only 3 production FFI calls already covered by `core-foundation-sys`.

## Decision

### 1. Collapse daemon runtime onto thread 0 (zero persistent background threads)

- **Non-blocking `IpcServer` on `CFRunLoop`:** Deepen `ipc_server` into a non-blocking state machine (64 KiB max read cap returning `DaemonResponse::Error` before closing on oversize payloads, 5 s per-client idle timeout, 32-connection cap, `SocketGuard::tick` driven on the existing 2 s sweep). On macOS, attach the listener and active client descriptors directly to thread 0's `CFRunLoop` via `CFSocket` on `kCFRunLoopCommonModes` (works identically in **UI mode** and **Headless mode** with 0 IPC threads). Keep a thin `poll(2)` driver only for non-macOS and `ipc_integration` tests.
- **Zero-thread signal handling:** On macOS, install `DISPATCH_SOURCE_TYPE_SIGNAL` sources for `SIGINT` and `SIGTERM` on `_dispatch_main_q` (which thread 0's `CFRunLoop` drains in both **UI mode** and **Headless mode**). On non-macOS, use a small `libc::sigaction` handler setting an `AtomicBool`. Consolidate the three duplicate `dispatch_async_f` / `_dispatch_main_q` FFI declarations into `macos::cf` and share one daemon activation helper across `run_ui` and `run_headless`.
- **Zero-idle `Skip` / update check:** Schedule the 6-hour check cadence from thread 0 (gated on `menubar.enabled == true`, so disabling the menubar immediately stops future checks) and spawn a short-lived ephemeral `std::thread` only when a check is due so `/usr/bin/curl` never blocks thread 0.
- **Zero-thread detached child reaping (`ChildReaper`):** Retain spawned `Child` handles from both `autostart` and menubar actions (`openAccessibility:`, `runUpdateNow:`) in one shared non-blocking `ChildReaper` queue drained via `child.try_wait()` on the existing 2 s sweep (and on the 1 s Accessibility trust-poll timer before activation), preventing zombie PIDs with zero background threads.
- **Autorelease discipline:** Wrap thread-0 startup (`run_ui`, `run_headless`), the Headless trust-wait loop, `menubar::sync_enabled_on_main`, and `cg_display::refresh_appkit_screen_list` in `objc2::rc::autoreleasepool`.

### 2. Trim dependencies and enable `panic = "abort"` in release builds

- **Drop `tokio` and `ctrlc`:** Replace `tokio::sync::mpsc` with `std::sync::mpsc::sync_channel`, removing `tokio`, `pin-project-lite`, `ctrlc`, `dispatch2`, and `nix`.
- **Enable `panic = "abort"` in `[profile.release]`:** Strips unwind tables and landing pads (~250–350 KB). `launchd` manages crash restarts and `socket_guard::bind_first` reclaims stale sockets automatically.
- **Trim `env_logger` and `clap`:** Drop `env_logger`'s `humantime` (`jiff`) and `auto-color` features, formatting `HH:MM:SS` timestamps via `libc::localtime_r` (~10 lines, zero crates). Switch `clap` to `default-features = false, features = ["std", "derive", "help", "usage"]` (plain-text help, dropping 7 color/suggestion crates).
- **Retire `anyhow` and `core-foundation` crate:** Standardize the 4 internal `anyhow` call sites on `Result<_, String>`, fold the 3 high-level `core-foundation` calls (`CFString`/`CFDictionary`) into `macos::cf` over `core-foundation-sys`, and move `block2` under macOS target dependencies.

## Considered Options

- **Setting `SIGCHLD = SIG_IGN` for `autostart` children:** Rejected — POSIX `SIG_IGN` on `SIGCHLD` causes `waitpid` to fail with `ECHILD`, which breaks `std::process::Command::output()` used by `pengwm_core::release::check` (`curl`) and `launchd.rs` (`launchctl`). Non-blocking `Child::try_wait()` on the 2 s sweep avoids zombies without disturbing `waitpid`.
- **Keeping one background `poll(2)` IPC thread:** Rejected — leaving a dedicated IPC thread preserves 4 Hz wakeups or cross-thread synchronization when `CFRunLoop` already multiplexes every other macOS event source on thread 0.
- **Keeping unwind tables (`panic = "unwind"`) in release:** Rejected — zero `catch_unwind` sites exist, and `Drop` cleanups on an unexpected panic are already non-load-bearing because `SIGKILL`/crash paths rely on `launchd` respawn and `bind_first` socket recovery.

## Measured Results

Release binary (`target/release/pengwm`, ARM64 macOS):

| Metric | Before (`e7a5992`) | After ADR-0014 (`7f97419`) | After `OsAdapter` + dead-code prune (`f552c82`) |
| --- | ---: | ---: | ---: |
| Stripped release binary | ~2.1 MB | `1,762,016 B` (1.68 MiB) | **`1,744,000 B` (1.66 MiB)** |
| `__TEXT` segment | `2,015 KB` | `1,605,632 B` | **`1,589,248 B` (-21.1%)** |
| `__eh_frame` + `__gcc_except_tab` + `__unwind_info` | `258.5 KB` | `60,636 B` | **`60,436 B` (-76.6%)** |
| Persistent daemon background threads | 3 (UI) / 2 (Headless) + per-CLI + per-autostart | **0** | **0** |

Live macOS `footprint` and thread count (`ps -M`) on `target/release/pengwm`:

| Mode | `phys_footprint` (peak) | OS Threads (`ps -M`) | `IOAccelerator` / `CoreAnimation` / `CG Image` |
| --- | ---: | ---: | ---: |
| UI mode | **13 MB** (13 MB) | 5 (0 daemon bg threads) | 64 KB / 48 KB / 64 KB |
| Headless mode | **6,785 KB** (7,009 KB) | **5** (-2 vs. ADR-0012's 7) | **0 B / 0 B / 0 B** |

## Consequences

- **Zero persistent daemon background threads** in both **UI mode** and **Headless mode**, zero 4 Hz idle wakeups, and bounded 64 KiB IPC reads.
- **Significantly smaller release binary & dependency graph** (15+ fewer transitive crates across `tokio`, `ctrlc`/`nix`/`dispatch2`, `jiff`, `anstream`/`anstyle`/`strsim`, `anyhow`, and `core-foundation`).
- **Release panics abort immediately** without running `Drop` destructors; `launchd` handles restart recovery.
- **CLI help is plain text** without ANSI styling or typo suggestions; `RUST_LOG` stderr keeps compact `HH:MM:SS` local timestamps.
