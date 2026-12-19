# Configuration

Create `~/.config/pengwm/config.toml` to customize PengWM. If you set
`XDG_CONFIG_HOME`, use `$XDG_CONFIG_HOME/pengwm/config.toml` instead.
PengWM uses defaults for omitted settings and watches the file for changes.
Run `pengwm reload-config` to reload explicitly.

| To change | Go to |
| --- | --- |
| Gaps, tile limit, or focus on switch | [Settings](#settings) |
| Workspace names, app routing, or saved layouts | [Workspaces](#workspaces) · [Session](#session) |
| Menubar, workspace pills, or headless mode | [Menubar & Headless Mode](#menubar--headless-mode) |
| Fullscreen, dialogs, or floating apps | [Windows](#windows) |
| Shortcuts or the prefix key | [Keybindings](#keybindings) |

## Settings

| Key                    | Type   | Default | Description                               |
| ---------------------- | ------ | ------- | ----------------------------------------- |
| `gap_outer`            | int    | `10`    | Points between windows and the screen edge |
| `gap_inner`            | int    | `5`     | Points between adjacent windows |
| `max_tiles`            | int    | `4`     | Maximum tiled windows per workspace, with excess windows displayed as overlays (minimum `1`) |
| `restricted_apps`      | list   | `[]`    | Bundle ids of apps whose windows always pop out as centered overlays — never tiled (see [Popups](#popups)) |
| `restore_last_session` | bool   | `true`  | Restore last session (workspace layout/focus) from `~/.local/share/pengwm/state.toml` on startup — new windows still route by config, then the active workspace |
| `focus_first_on_switch` | bool | `false` | Focus the first tile by position on each workspace switch. By default, focus returns to the workspace's last focused window. |
| `main_ratio`           | float  | `0.6`   | Share of the split the first window takes in the `main-horizontal` / `main-vertical` presets (clamped to 0.2–0.8) |
| `prefix`               | string | `"alt-space"` | Chord that arms the tmux-style prefix window, e.g. `"ctrl-b"` |
| `prefix_timeout_ms`    | int    | `1000`  | How long the prefix stays armed for follow-ups, in milliseconds |
| `pill_enabled`         | bool   | `true`  | Show centered workspace pills after explicit workspace requests |
| `pill_duration_ms`     | int    | `500`   | How long workspace pills remain visible, in milliseconds |
| `locked_indicator`     | bool   | `true`  | Show a monochrome locked pill (`"{number} · {name} · locked"`) on refused workspace switches and a muted `locked` indicator in the menubar for displays in Space limbo (respects `pill_enabled` and `[menubar] enabled`; hot-reloadable) |

For example, start with smaller gaps and room for six tiles per workspace.

```toml
gap_outer = 8
gap_inner = 4
max_tiles = 6
```

## Workspaces

PengWM starts with eight workspaces, **ws-1** through **ws-8**, shared across
monitors. Each workspace lives on one monitor at a time. Selecting a workspace
already visible on another monitor moves focus there.

New tileable windows open on the focused workspace by default. Set
`new_window_placement = "app-rules"` under `[windows]` to enable app routing
with the `apps` lists. PengWM matches bundle IDs and display names without
regard to case. Unlisted apps still open on the focused workspace.

When the workspace is full, new windows appear as centered overflow overlays.
An explicit workspace selection carries them to that workspace, including one
shown on another monitor. Full destinations keep them as overlays. Available
slots admit windows in opening order, and each window stays on its home
workspace once tiled. A slot opening before a switch also admits waiting
windows immediately. Clicking or focusing another monitor leaves overflow
on its current monitor.

Explicit moves and enabled app rules establish a home immediately. Windows
waiting at an established home stay there as overlays when full. Free slots
serve returning settled windows first, explicitly placed windows second, and
traveling overflow third, using opening order within each group. Minimizing
traveling overflow pauses carrying, and restoring it resumes placement on its
previous workspace. `pengwm cycle-window` and `pengwm cycle-window --backward`
reach tiles and overlays.

| Key         | Type   | Description                                                  |
| ----------- | ------ | ------------------------------------------------------------ |
| `name`      | string | Workspace name (shown in the bar and menubar)                |
| `apps`      | list   | Bundle ids / app names whose windows route to this workspace |
| `monitor`   | int/string | Initial display hint. Use the numeric display ID (as an integer or string). Omitting it defaults to the primary display. |
| `autostart` | list   | Shell commands to run once when this workspace is created (not on session restore) |

`[[workspaces]]` replaces the default list on a fresh start. Put workspaces in
the order you want to select them. `pengwm workspace 1` selects the first one.
To use a new list after running PengWM, quit it, run `pengwm clear-session`,
then start it again. Clearing the session discards saved layout and window
placement. See [Session](#session) for details.

This example creates five named workspaces and routes listed apps to them.
If your file already has a `[windows]` table, add `new_window_placement` there.

```toml
[windows]
new_window_placement = "app-rules"

[[workspaces]]
name = "Development"
apps = ["com.apple.dt.Xcode", "com.googlecode.iterm2", "iTerm2", "Code"]
autostart = ["open -a Ghostty"]

[[workspaces]]
name = "Browsing"
apps = ["com.apple.Safari", "com.google.Chrome", "Chrome", "Firefox"]

[[workspaces]]
name = "Notes"
apps = ["com.apple.Notes", "md.obsidian", "Obsidian"]

[[workspaces]]
name = "Music"
apps = ["com.apple.Music", "com.spotify.client", "Spotify"]

[[workspaces]]
name = "Messaging"
apps = ["com.apple.MobileSMS", "com.hnc.Discord", "Slack", "WhatsApp"]
```

`monitor` is an initial hint. PengWM can move workspaces across displays as
you switch. On restore, workspaces assigned to a disconnected display are
remapped to the primary display with their windows intact. `autostart` runs
once per workspace on a fresh start regardless of the display hint.

### Session

On `pengwm quit` (or SIGTERM/SIGINT) the daemon atomically saves the session to
`~/.local/share/pengwm/state.toml` (`$XDG_STATE_HOME/pengwm/state.toml` if set):
active workspace per monitor, workspace names/monitors, gaps, and the split
skeleton metadata, plus verified live-window homes and pending overflow order.

- `restore_last_session = true` (default) restores topology, active workspaces,
  gaps, and homes/order for surviving windows whose identity can be verified.
  Recovery requires matching OS boot, process start, PID, window id, and a
  readable unique accessibility identifier. Apps without that evidence use
  fresh-window placement. App/title diagnostic records alone cannot establish
  identity. An app relaunch or OS reboot also uses fresh placement.
- Placement changes are also saved periodically. An abrupt failure can lose
  changes since the last successful save, normally up to ten seconds.
- `restore_last_session = false` always starts from `config.toml`.
- A corrupt/missing session falls back to defaults with a warning.
- After quitting PengWM, run `pengwm clear-session` to delete the saved state
  and start fresh on the next launch.
- `autostart` does **not** run when restoring a session.

## Menubar & Headless Mode

The menu-bar item lists workspaces and their apps, marks the active workspace
(and shows a muted monochrome `locked` indicator on rows locked to a
Space-limbo display when `locked_indicator = true`), and switches workspaces when
you click one. **Quit PengWM** behaves like
[`pengwm quit`](commands.md#quit). Long lists scroll within a panel up to 400 points tall
or 70% of the usable screen height, whichever is smaller.

| Key       | Type | Default | Description                                        |
| --------- | ---- | ------- | -------------------------------------------------- |
| `enabled` | bool | `true`  | Whether `pengwm` displays the in-process menubar   |

```toml
[menubar]
enabled = true
```

To run in headless mode, set the top-level `pill_enabled = false` and
`[menubar] enabled = false` before starting PengWM. While the UI is running,
you can toggle either setting by reloading. Starting the UI from headless
mode requires a restart. See [ADR-0012](adr/0012-cpu-drawn-pills-and-headless-fast-path.md).

## Windows

Visibility and lifecycle settings scoped under `[windows]`.

| Key               | Type   | Default        | Description                                                                                   |
| ----------------- | ------ | -------------- | --------------------------------------------------------------------------------------------- |
| `new_window_placement` | string | `"current-workspace"` | New-window routing, either `"current-workspace"` or `"app-rules"` |
| `hidden_strategy` | string | `"bottom_edge"` | `"bottom_edge"` leaves a small strip visible in Mission Control. `"far_offscreen"` hides windows completely. |
| `fullscreen`      | string | `"park"`       | `"park"` frees the tile while fullscreened and returns the window to its home, waiting as a bound overlay when full. `"tile"` keeps the tree slot. |
| `popup_ratio`     | float  | `0.75`         | Share of the usable area a popup overlay takes (clamped to 0.1–1.0). See [Popups](#popups).    |
| `magnify_ratio`   | float  | `0.75`         | Share of the usable area used by `toggle-magnify` (clamped to 0.1–1.0).                         |
| `float_apps` | list | [See defaults](#untracked-windows) | Apps whose windows float across workspace switches. |
| `float_level_overlays` | bool | `true` | Treat macOS overlay-level windows as [untracked windows](#untracked-windows). |

```toml
[windows]
hidden_strategy = "bottom_edge" # or "far_offscreen"
fullscreen = "park"             # or "tile"
popup_ratio = 0.75
magnify_ratio = 0.75
```

### Native Spaces

PengWM manages only the first user desktop of each display. Both later user
desktops (Desktop 2+) and native fullscreen Spaces put that display in **Space
limbo** while system Spaces (such as Mission Control) remain exempt. This is
per display, so a first-desktop monitor stays fully managed while another is in
Space limbo (and single-monitor setups freeze actions and lock the Desktop-1
workspace while away).

While a display is in Space limbo, its Desktop-1 workspace stays locked there
and commands acting on it are refused. From a managed display, you can still
pull or move windows to any hidden workspace in the global pool (even if it was
last shown on a now-limbo display); from a Space-limbo display, switching to a
workspace already visible on a managed display moves focus there, and
directional monitor commands (`focus-display-*`, `move-window-to-display-*`)
can escape limbo or skip over limbo displays on 3+ monitor setups.

The Space gate itself is always on and has no disable key — see
[ADR-0007](adr/0007-native-space-gate.md). Top-level `locked_indicator`
(default `true`, hot-reloadable) toggles the monochrome locked pill flashed on
refused `workspace-N` requests and the muted `locked` indicator in the menubar
dropdown (respecting `pill_enabled` and `[menubar] enabled`). The detector is
a read-only SkyLight query; if it is unavailable the WM fails open and manages
every display.

### Fullscreen

Entering macOS native fullscreen moves the display to a native fullscreen Space,
putting that display in **Space limbo** alongside Desktop 2+ Spaces (see
[Native Spaces](#native-spaces) and [ADR-0007](adr/0007-native-space-gate.md)).
PengWM locks the display's Desktop-1 workspace and refuses layout, focus,
close, resize, and workspace actions on that display while it remains in
fullscreen, though focusing a fullscreen-parked window via click or `Cmd+Tab`
still updates `focused_output` to that display.

With `fullscreen = "park"` (default), entering macOS fullscreen still frees the
window's tile slot in the model so remaining siblings reflow when the display
returns to Desktop 1; exit reconciliation waits until the display leaves Space
limbo before returning the window to its workspace (as an overlay if the
workspace filled up in the meantime).
While fullscreened macOS owns the window's geometry; PengWM makes no writes
to it. Hiding or minimizing a fullscreened window hands it to the normal
hide flow (it returns through un-hide, not through un-fullscreen). Popups
(dialogs, restricted-app windows, floating panels) are never fullscreen-parked
— they sit outside the tree to begin with. `fullscreen = "tile"` restores the
pre-0.7 behavior: the window keeps its tree slot while fullscreened and
macOS refuses PengWM's geometry writes until it is unfullscreened.

### Popups

PengWM never tiles popup windows — it tracks them on their workspace and
renders each as a centered overlay (same tmux-popup geometry as
`toggle-magnify`, sized by `popup_ratio`). A window becomes a popup when:

- its app is listed in `restricted_apps` (every newly discovered window of
  those apps opens as a popup and never tiles — for example, app launchers;
  a config reload doesn't re-route windows that are already tiled), or
- its macOS subrole is `AXDialog`, `AXSystemDialog`, or `AXFloatingWindow`
  (app dialogs, system dialogs, PiP / launcher / Chromium popups).

Sheets and unknown-subrole windows are left alone, as always. Popups are
placed once when they appear (and re-placed on wake) and can be dragged
freely afterwards — nothing snaps them back. They hide with their workspace
and return on top when you switch back. They never count against
`max_tiles` and never persist across restarts.

### Untracked windows

Untracked windows are *not* managed at all in the tiling sense: never tiled,
never hidden when you switch workspaces, and re-raised above the newly shown
windows on every switch, until you close them (or app-hide them with
Cmd-H). They stay exactly where macOS or you put them, on top, across every
workspace on their monitor. They don't count against `max_tiles` and don't
show in the menubar's workspace lists.

Two things make a window untracked:

- **Overlay level (structural):** a window macOS itself keeps off the normal
  window level — PiP players, call decks, always-on-top palettes, the
  level-3 `AXStandardWindow` windows some apps float. Detected from the macOS
  window level at creation; first classification wins. Set
  `float_level_overlays = false` under `[windows]` if you'd rather see these
  tiled (only affects windows discovered after the change).
- **`float_apps` (app-level):** bundles whose every window should float this
  way. Defaults:

  ```toml
  [windows]
  float_apps = [
    "com.apple.systempreferences", "System Settings",
    "com.apple.calculator", "Calculator",
    "com.apple.PhotoBooth", "Photo Booth",
  ]
  ```

  Matched like `restricted_apps` (bundle id or app name,
  case-insensitive) and only applied to windows discovered after the
  config change; a reload doesn't re-route windows already in the tree.

  **Games and game clients are permanently ignored** by a built-in layer
  that applies to every user and cannot be removed by config — launchers
  (Steam, Epic, GOG Galaxy, Battle.net, Riot Client, EA app/Origin,
  Ubisoft Connect, Amazon Games, Rockstar, Heroic, GeForce NOW,
  Moonlight, Prism Launcher), runners (Whisky, CrossOver, PlayCover),
  and widely-installed native games (World of Warcraft, Diablo IV,
  Hearthstone, StarCraft II, Minecraft, Baldur's Gate 3, Civilization
  VI). Your `float_apps` adds to that layer; it cannot replace it. Add
  further titles by name or bundle id here.

Untracked windows are deliberately different from popups: a popup belongs to
the workspace it appeared on (hides with it, comes back on switch-back); an
untracked window belongs to no workspace and never hides.

To temporarily take a tileable window out of the layout, use
[**Option+P**](commands.md#toggle-pop-out) rather than `float_apps`. If you
define your own keybindings, add `alt-p = "toggle-popout"` to use the shortcut.

### Corner radius

The former `[bar]` used `corner_radius` to match the system window chrome.
The workspace pill uses a fixed radius. See [ADR-0012](adr/0012-cpu-drawn-pills-and-headless-fast-path.md).

### Themes

Theme files applied to the former `[bar]`. The workspace pills that followed
use a built-in appearance. See the [workspace HUD design](specs/0001-workspace-hud.md#why-the-removed-bars-shape-is-off-the-table-short-term).

## Keybindings

Write `modifier-key = "action"` entries at the top of `config.toml`, before
the first table header, or put them in a `[keybinds]` table. With no bindings
defined, PengWM uses the [default shortcuts](getting-started.md#default-keybindings).
As soon as you define a binding, your entries replace the built-in set.
Include the defaults you want to keep.

### Modifiers

| Token              | Key         |
| ------------------ | ----------- |
| `cmd` / `command`  | Command (⌘) |
| `alt` / `option`   | Option (⌥)  |
| `ctrl` / `control` | Control (⌃) |
| `shift`            | Shift (⇧)   |

Join modifiers with `-`, e.g. `cmd-shift`, `cmd-alt-ctrl`.

### Actions

| Action                                                       | Description                                   |
| ------------------------------------------------------------ | --------------------------------------------- |
| `focus-left` / `focus-right` / `focus-up` / `focus-down`     | Move focus in direction                       |
| `move-window-left` / `move-window-right` / `move-window-up` / `move-window-down` | Move focused window into the neighbor's space |
| `focus-display-left` / `focus-display-right` / `focus-display-up` / `focus-display-down` | Move focus to the monitor in direction (defaults: `alt-ctrl-h/j/k/l`) |
| `move-window-to-display-left` / `move-window-to-display-right` / `move-window-to-display-up` / `move-window-to-display-down` | Throw focused window to the monitor in direction (defaults: `alt-cmd-h/j/k/l`) |
| `workspace-<id>`                                             | Switch to the workspace at a 1-based position in the list |
| `move-window-to-workspace-<id>`                              | Move the focused window to that workspace |
| `split-horizontal` / `split-vertical`                        | Split the focused area                        |
| `close`                                                      | Close the focused window                      |
| `cycle-layout`                                               | Advance to the next layout preset             |
| `toggle-magnify`                                             | Toggle magnify popup on the focused window    |
| `toggle-popout`                                              | Pop out or re-tile the window with macOS focus (default: `alt-p`) |
| `select-layout-even-horizontal` / `select-layout-even-vertical` / `select-layout-main-horizontal` / `select-layout-main-vertical` / `select-layout-tiled` | Rearrange into a tmux-style preset |
| `resize-pane-left` / `resize-pane-right` / `resize-pane-up` / `resize-pane-down` | Push the divider one step in the direction |
| `set-gap-outer-{pixels}` / `set-gap-inner-{pixels}`          | Set gaps                                     |
| `reload-config`                                              | Reload configuration from disk                |
| `query-state`                                                | Dump workspace state to stdout                |
| `quit`                                                       | Shut down the daemon and the menubar          |
| `reveal-all`                                                 | Re-tile all hidden windows into their workspaces (daemon-down recovery) |

### Example

This example keeps common shortcuts. Copy the bindings you want to use.

```toml
# Vim-style focus
alt-h = "focus-left"
alt-j = "focus-down"
alt-k = "focus-up"
alt-l = "focus-right"

# Window movement
alt-shift-h = "move-window-left"
alt-shift-j = "move-window-down"
alt-shift-k = "move-window-up"
alt-shift-l = "move-window-right"

# Workspaces
alt-1 = "workspace-1"
alt-2 = "workspace-2"
alt-3 = "workspace-3"

# Move to workspace
alt-shift-1 = "move-window-to-workspace-1"
alt-shift-2 = "move-window-to-workspace-2"

# Layout
alt-t = "cycle-layout"
alt-m = "toggle-magnify"
alt-p = "toggle-popout"
cmd-shift-r = "reload-config"

# tmux-style presets and resizing
alt-ctrl-shift-h = "resize-pane-left"
alt-ctrl-shift-l = "resize-pane-right"
alt-ctrl-shift-k = "resize-pane-up"
alt-ctrl-shift-j = "resize-pane-down"
alt-ctrl-1 = "select-layout-even-horizontal"
alt-ctrl-2 = "select-layout-even-vertical"
alt-ctrl-3 = "select-layout-main-horizontal"
alt-ctrl-4 = "select-layout-main-vertical"
alt-ctrl-5 = "select-layout-tiled"

# Display movement
alt-ctrl-h = "focus-display-left"
alt-ctrl-l = "focus-display-right"
alt-ctrl-k = "focus-display-up"
alt-ctrl-j = "focus-display-down"
alt-cmd-h = "move-window-to-display-left"
alt-cmd-l = "move-window-to-display-right"

# NOTE: arrow keys (option-arrow) are deliberately left unbound — macOS
# text editing owns them.
```

### Prefix key

Like tmux's `ctrl-b`, the prefix (default `alt-space`, settable via the
top-level `prefix` key) arms a ~1s window (`prefix_timeout_ms`) where the full
action table above is reachable from short follow-ups — and it is purely
additive, so every direct bind keeps working.

- Hit `alt-space`, release, then type a bare key: it inherits the prefix
  modifiers, so `prefix, h` behaves like `alt-h` and `prefix, 1` like `alt-1`
  (workspace switching, tmux-style). Exact chords work too.
- Repeatable actions (resize, focus, presets, splits, display moves) extend
  the window, so `prefix, h, h, h` keeps moving focus left without re-arming.
  One-shot actions (`close`, `quit`, …) fire once and disarm.
- An unmatched key disarms and passes through, so normal typing is never
  swallowed beyond the armed window.

### Key Codes

Letter keys use their QWERTY keycodes.
