# CLI Commands

Run `pengwm --help` to list commands or `pengwm <command> --help` to see the
arguments for a specific command. See [Getting Started](getting-started.md)
for installation and default shortcuts.

| Task | Commands |
| --- | --- |
| Navigate windows | [Focus](#focus) · [Cycle Window](#cycle-window) |
| Move or close a window | [Move Window](#move-window) · [Move Window to Workspace](#move-window-to-workspace) · [Move Window to Display](#move-window-to-display) · [Close](#close) |
| Switch workspaces or monitors | [Workspace](#workspace) · [Focus Display](#focus-display) |
| Change the layout | [Split](#split) · [Cycle Layout](#cycle-layout) · [Select Layout](#select-layout) · [Resize Pane](#resize-pane) · [Outer Gap](#set-gap-outer) · [Inner Gap](#set-gap-inner) |
| Work with one window | [Toggle Magnify](#toggle-magnify) · [Toggle Pop-out](#toggle-pop-out) |
| Manage PengWM | [Daemon](#daemon) · [Update](#update) · [Reload Config](#reload-config) · [State](#state) · [Reveal All](#reveal-all) · [Clear Session](#clear-session) · [Quit](#quit) |

## Focus

```bash
pengwm focus left
```

Move keyboard focus to the nearest window in the given direction. Use `left`,
`right`, `up`, or `down` here and for the other directional commands below.

## Cycle Window

```bash
pengwm cycle-window
pengwm cycle-window --backward
```

Cycle focus through the current workspace's tiles and overlays, wrapping at
either end. To reach windows behind stacked overlays from the keyboard, bind
`cycle-window` or `cycle-window-backward` in your [configuration](configuration.md#keybindings).

## Move Window

```bash
pengwm move-window right
```

Swap the focused window with its neighbor in the given direction. When the
focused window is an overflow overlay, the move carries it to the workspace
of the neighboring display instead — it tiles there if a slot is open and
waits as a bound overlay when the destination is full.

## Split

```bash
pengwm split horizontal
```

Choose `horizontal` to stack windows above and below a horizontal divider,
or `vertical` to place them side by side. With a window focused, the split
applies when the next window opens.
With a split container focused, it changes that container's orientation.

## Workspace

```bash
pengwm workspace 2
```

Switch by the workspace's position in the global list. `1` selects the first
`[[workspaces]]` entry. If the workspace is already visible on another
monitor, focus moves to that monitor and both displays keep their workspaces.
PengWM moves hidden windows to the bottom edge without resizing them by
default. See [`hidden_strategy`](configuration.md#windows) for the offscreen option.

## Move Window to Workspace

```bash
pengwm move-window-to-workspace 3
```

Move the focused window to a different workspace. The window is removed
from the current workspace and inserted into the target. A full target receives
the window as a workspace-bound overlay until a tile slot opens. Explicit
placement establishes its home and ends traveling overflow behavior.

## Focus Display

```bash
pengwm focus-display left
```

Move focus to the workspace shown on the monitor in the given direction.
An empty destination still becomes the focused monitor for the next workspace
command. The default shortcuts use Option+Control with H/J/K/L.

## Move Window to Display

```bash
pengwm move-window-to-display right
```

Move the focused window to the visible workspace on the monitor in the given
direction. If the workspace is full, the window waits there as an overlay.
Focus stays on the source monitor. The default shortcuts use Option+Command
with H/J/K/L.

## Cycle Layout

```bash
pengwm cycle-layout
```

Advance the focused workspace to the next preset in
`even-horizontal → even-vertical → main-horizontal → main-vertical → tiled`
order (wrapping, per-workspace). Default bind: `alt-t`.

## Toggle Magnify

```bash
pengwm toggle-magnify
```

Toggle a centered, enlarged view of the focused window. By default, it fills
75% of the usable width and height. Set `magnify_ratio` in the
[`[windows]` table](configuration.md#windows) to change the size. Magnify
persists when focus moves and ends when the window closes. The default
shortcut is Option+M.

## Toggle Pop-out

```bash
pengwm toggle-popout
```

Take the window that has macOS keyboard focus out of tiling without moving or
resizing it. This works on tiles and tileable overflow overlays, not on popups
or windows that were already untracked. Default bind: Option+P (`alt-p`).

A popped-out window stays on its display when you switch workspaces. Like
untracked windows, it is raised when the visible workspace changes there.
Both kinds of window keep keyboard focus if they already had it and the
switch stays on their display; a background window does not take focus.

Focus the popped-out window and press Option+P again to put it back into the
workspace visible on its display. It tiles if there is room. If not, it stays
focused as a traveling overflow overlay and can follow explicit workspace
switches until a tile slot opens. After it tiles, it stays in that workspace.

Minimizing the window, hiding its app, or reloading config does not cancel
pop-out. Closing the window or restarting PengWM ends it.

## Close

```bash
pengwm close
```

Press the focused window's close button through macOS Accessibility.

## Select Layout

```bash
pengwm select-layout main-horizontal
```

Choose `even-horizontal`, `even-vertical`, `main-horizontal`, `main-vertical`,
or `tiled`. The `main-*` presets reserve a larger share for the first window,
controlled by [`main_ratio`](configuration.md#settings) (default `0.6`).
Selecting a preset clears magnify and resets manual pane sizes.

## Resize Pane

```bash
pengwm resize-pane right
```

Push the focused window's edge one step (5%) in the given direction. Pushing
toward a neighbor grows the window. At the screen edge, the same command
moves the opposite divider and shrinks the window. Panes keep at least a 10%
share. Manual sizes survive windows opening and closing until you apply a preset.

## Set Gap Outer

```bash
pengwm set-gap-outer 12
```

Set the outer gap (between windows and screen edge) in points.

## Set Gap Inner

```bash
pengwm set-gap-inner 6
```

Set the inner gap (between adjacent windows) in points.

## Reload Config

```bash
pengwm reload-config
```

Re-read the [configuration file](configuration.md) and apply settings that
support live reload.

## State

```bash
pengwm state
```

Print the current daemon state — workspaces, window counts, and focused
windows — as JSON.

## Reveal All

```bash
pengwm reveal-all
```

Ask the running daemon to re-tile its hidden windows. If PengWM is down,
[recover stranded windows through Mission Control](troubleshooting.md#windows-are-stranded-offscreen-daemon-died-mid-hide).

## Clear Session

```bash
pengwm clear-session
```

Delete the persisted session. Run after quitting PengWM to start the next
session from `config.toml`; a running daemon can save the session again.

## Quit

```bash
pengwm quit
```

Save the session, shut down the daemon and menubar, and unload the LaunchAgent
job for the current login session.

## Daemon

```bash
pengwm daemon
```

Start the daemon in the current terminal. Running `pengwm` without arguments
does the same. The installed LaunchAgent normally starts it for you.

## Update

```bash
pengwm update
```

Check for a newer release from an installed copy and prompt before installing.
This command can run while the daemon is stopped. Use `--yes` for unattended
updates. See [Update or uninstall](getting-started.md#update-or-uninstall).
