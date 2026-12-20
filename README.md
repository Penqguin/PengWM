<h1><img src="docs/images/pengwm-logo.png" alt="PengWM" width="357" height="117"></h1>

PengWM is a tiling window manager for macOS. It arranges windows as you open
them and lets you move between tiles, workspaces, and displays with the
keyboard. It uses macOS Accessibility and Core Graphics APIs with System
Integrity Protection enabled.

[Getting started](docs/getting-started.md) · [Configuration](docs/configuration.md) · [Commands](docs/commands.md) · [Troubleshooting](docs/troubleshooting.md)

## Demo

[Watch the full demo in the original resolution](docs/images/pengwm-demo.mp4) (1:01)

<details open>
<summary>Part 1 · Opening and tiling terminals (0:00–0:15)</summary>

![PengWM arranges terminal windows side by side](docs/images/pengwm-demo-1.webp)

</details>

<details>
<summary>Part 2 · Splitting tiles (0:15–0:30)</summary>

![Terminal windows split into columns and rows](docs/images/pengwm-demo-2.webp)

</details>

<details>
<summary>Part 3 · Resizing the system monitor (0:30–0:45)</summary>

![The system monitor switches between a single tile and the full workspace](docs/images/pengwm-demo-3.webp)

</details>

<details>
<summary>Part 4 · Working across multiple tiles (0:45–1:01)</summary>

![A system monitor and terminal windows share a tiled workspace](docs/images/pengwm-demo-4.webp)

</details>

## Quick Start

On macOS 14 (Sonoma) or later, enable **Displays have separate Spaces** in
**System Settings → Desktop & Dock**, then install PengWM.

```bash
curl -fsSL https://pengwm.penqguin.com/install.sh | bash
```

The installer starts PengWM. When prompted, grant **Accessibility** access
to `~/.pengwm/bin/pengwm` in **System Settings → Privacy & Security →
Accessibility**.

Open two windows on your display’s first desktop. Try **Option+H** or
**Option+L** to move focus, **Option+2** to switch workspaces, and
**Option+T** to cycle layouts. The menubar icon also lets you switch
workspaces with a click.

See [Getting Started](docs/getting-started.md) for the default shortcuts,
setup checks, updates, and uninstall instructions.

![PengWM tiling two sample macOS windows side by side, with workspace shortcuts on the left and a config.toml example on the right](docs/images/pengwm-workspace.webp)

## How PengWM works

- **Tiling.** New windows go to the focused workspace. Cycle layouts, resize
  tiles, or press **Option+P** to let the focused window float. Press it again
  to re-tile the window.
- **Workspaces across displays.** Eight workspaces are available by default.
  They share one set of names across displays, and selecting a workspace
  already visible on another display focuses that display.
- **Native Spaces.** PengWM tiles on each display’s first macOS desktop.
  You can still use Mission Control to visit your other desktops.
- **Configuration.** Edit `~/.config/pengwm/config.toml` to change gaps,
  shortcuts, workspace names, or app routing. PengWM reloads most settings
  when you save.

## Project Structure

| Crate | Role |
| --- | --- |
| `pengwm-core` | Platform-independent layout engine, workspace logic, and IPC types |
| `pengwm-daemon` | The `pengwm` binary, including the daemon, CLI, menubar, and workspace pills |

See the [documentation index](docs/README.md) for user and contributor guides,
or the [changelog](CHANGELOG.md) for release notes.

## Contributing

### Testing

Run the workspace test suite. Core tests are platform-independent. Live window management checks require macOS and Accessibility access.

```bash
cargo test
```

This runs the full suite covering:

- **Layout engine:** window placement, gaps, ratios, nested splits, magnify
- **Workspace tree:** add/remove/focus/swap windows, split direction alternation
- **DisplaySet:** global workspace pool, swap-on-switch, output moves, monitor add/remove
- **StateManager:** command dispatch, event handling, workspace switching
- **Layout-write policy:** skip-if-unchanged, gone grace, pinned-write backoff
- **Wake resync:** deferred AX probing, deadline commit
- **Keybind parsing:** modifier combinations, action names, TOML parsing
- **IPC round-trip:** UDS send/receive/response (macOS only, no AX required)

### Visual / Interactive Testing

For visual testing against a real display, stop the installed instance and
run a development build with debug logging.

```bash
cargo build
PENGWM_DEV=1 RUST_LOG=debug ./target/debug/pengwm
```

In another terminal, send commands through the CLI to see windows
rearrange in real time:

```bash
./target/debug/pengwm focus right
./target/debug/pengwm split horizontal
./target/debug/pengwm cycle-layout
```

To monitor state without visual side effects:

```bash
./target/debug/pengwm state | jq
```

### Code Quality

```bash
cargo clippy        # Lint checks
cargo fmt --check   # Formatting
cargo test          # All unit tests
```

### Architecture Notes

The project uses a **pure/dirty split** — `pengwm-core` is pure Rust with no
macOS dependencies and runs `cargo test` on any platform. `pengwm-daemon`
holds all macOS FFI and ships as the single `pengwm` binary: run it with no
arguments to start the daemon, or pass a subcommand to control a running
daemon. Key abstractions:

- **Workspace::layout()** — produces global-coordinate window rects
  from the tree. Tree internals (`NodeId`, `Arena`) are private.
- **OsAdapter trait** — the seam between state logic and macOS FFI.
  Two implementations: `MacOsAdapter` (real) and `TestAdapter` (mock).
- **WindowElementCache** — O(1) `WindowId → AXUIElementRef` lookup inside
  `MacOsAdapter`, populated by AX observer callbacks.

See [docs/architecture.md](docs/architecture.md) for the full design.
