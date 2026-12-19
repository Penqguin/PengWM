# Getting Started

[Documentation](README.md) · [Commands](commands.md) · [Configuration](configuration.md)

## Prerequisites

- Use **macOS 14 (Sonoma) or later**.
- Turn on **Displays have separate Spaces** in **System Settings → Desktop &
  Dock**. If macOS asks you to log out and back in, do that before testing.
- Start on the first macOS desktop on your display. PengWM tiles windows
  there and pauses management while a display is on another desktop or in
  native fullscreen (Space limbo). See [Native Spaces](configuration.md#native-spaces).

## Install and grant access

Install the latest release from Terminal.

```bash
curl -fsSL https://pengwm.penqguin.com/install.sh | bash
```

The installer places the binary at `~/.pengwm/bin/pengwm`, adds a CLI
symlink, and registers a LaunchAgent that starts PengWM now and at login.

When prompted, open **System Settings → Privacy & Security → Accessibility**
and enable access for `~/.pengwm/bin/pengwm`. PengWM waits for access before
it starts managing windows. When ready, the menubar icon lists your workspaces.

If Terminal can’t find `pengwm`, try `~/.pengwm/bin/pengwm state` and check
the installer output for the symlink directory to add to your shell’s
`PATH`.

## Try it on two windows

Open two Finder windows on the first desktop. PengWM should tile them as
they open. These actions let you try the basics from the keyboard or the CLI.

| Task | Default shortcut | CLI |
| --- | --- | --- |
| Focus the window on the left | **Option+H** | `pengwm focus left` |
| Send the focused window to workspace 2 | **Option+Shift+2** | `pengwm move-window-to-workspace 2` |
| Switch to workspace 2 | **Option+2** | `pengwm workspace 2` |
| Cycle the layout | **Option+T** | `pengwm cycle-layout` |

Use `pengwm state` to list workspaces and window counts. If nothing tiles,
check [Accessibility and desktop setup](troubleshooting.md#pengwm-doesnt-manage-any-windows).

## Default Keybindings

**Option** is written as `alt` in [config.toml](configuration.md#keybindings).
PengWM creates eight workspaces by default. The ninth workspace shortcut
applies when your configuration defines a ninth workspace.

| Keys | Action |
|------|--------|
| `Alt-h/j/k/l` | Focus left/down/up/right |
| `Alt-Shift-h/j/k/l` | Move window into the neighbor's space (swap) |
| `Alt-Ctrl-Shift-h/j/k/l` | Push the divider (resize, 5% steps) |
| `Alt-1..9` | Switch to workspace |
| `Alt-Shift-1..9` | Move window to workspace |
| `Alt-Ctrl-1..5` | tmux-style preset: even-horizontal, even-vertical, main-horizontal, main-vertical, tiled |
| `Alt-Ctrl-h/j/k/l` | Move focus between monitors |
| `Alt-Cmd-h/j/k/l` | Move window to another monitor |
| `Alt-t` | Cycle layout presets |
| `Alt-m` | Toggle magnify |
| `Alt-p` (Option+P) | [Pop out or re-tile the focused window](commands.md#toggle-pop-out) |
| `Alt-Space` then keys | Prefix: `prefix, h` acts like `Alt-h`, repeatable without re-arming |
| `Cmd-Shift-r` | Reload config |

Option+Arrow retains its macOS text-editing behavior with the default shortcuts.

## Update or uninstall

Run `pengwm update` from the installed copy and confirm the update when
prompted. The LaunchAgent restarts PengWM. If the menubar asks for
Accessibility access again, [refresh the permission](troubleshooting.md#pengwm-was-open-before-and-now-wont-open-after-an-update).

To uninstall while keeping your configuration, run the following command.
Omit `--keep-config` if you also want to remove the configuration.

```bash
curl -fsSL https://pengwm.penqguin.com/uninstall.sh | bash -s -- --keep-config
```

If the installer put the CLI symlink in `~/.local/bin`, pass
`--prefix "$HOME/.local/bin"` to the uninstall script. For a custom install,
pass the same `--home` and `--prefix` values you used when installing.

## Install from a checkout

Clone the repo and run `./install.sh` to install a prebuilt release. Use
`./install.sh --from-source` to build and install with Cargo.
See [Distribution](distribution.md) for version pinning and custom paths.

## Debugging

For an installed copy, inspect the LaunchAgent log.

```bash
tail -f ~/Library/Logs/pengwm.log
```

For development, build the daemon and run it from the checkout after
stopping the installed instance.

```bash
cargo build
PENGWM_DEV=1 RUST_LOG=debug ./target/debug/pengwm
```

Logs cover window discovery, focus changes, shortcut matches, and layout
decisions. See [Troubleshooting](troubleshooting.md) for common symptoms.
