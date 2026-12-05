# Configuration

PengWM looks for `~/.config/pengwm/config.toml` (or
`$XDG_CONFIG_HOME/pengwm/config.toml`). The file is watched at runtime — changes
apply on save (or via `pengwm reload-config`).

## Settings

| Key                    | Type   | Default | Description                               |
| ---------------------- | ------ | ------- | ----------------------------------------- |
| `gap_outer`            | int    | `10`    | Pixels between windows and screen edge    |
| `gap_inner`            | int    | `5`     | Pixels between adjacent windows           |
| `max_tiles`            | int    | `4`     | Maximum tiled windows per workspace, with excess windows displayed as overlays |
| `restricted_apps`      | list   | `[]`    | Bundle ids of apps whose windows always pop out as centered overlays — never tiled (see [Popups](#popups)) |
| `restore_last_session` | bool   | `true`  | Restore last session (workspace layout/focus) from `~/.local/share/pengwm/state.toml` on startup — new windows still route by config, then the active workspace |
| `main_ratio`           | float  | `0.6`   | Share of the split the first window takes in the `main-horizontal` / `main-vertical` presets (clamped to 0.2–0.8) |
| `prefix`               | string | `"alt-space"` | Chord that arms the tmux-style prefix window, e.g. `"ctrl-b"` |
| `prefix_timeout_ms`    | int    | `1000`  | How long the prefix stays armed for follow-ups, in milliseconds |
| `pill_enabled`         | bool   | `true`  | Show centered workspace pills after explicit workspace requests |
| `pill_duration_ms`     | int    | `500`   | How long workspace pills remain visible, in milliseconds |

```toml
gap_outer = 8
gap_inner = 4
max_tiles = 6
restricted_apps = ["com.whatever.floating-app"]
main_ratio = 0.65
prefix = "alt-space"
prefix_timeout_ms = 1000
pill_enabled = true
pill_duration_ms = 500
```

## Workspaces

On startup the daemon creates one global set of eight named workspaces by
default (**ws-1** through **ws-8**) shared across all monitors, i3-style.
Each workspace lives on exactly one monitor at a time and each monitor shows
exactly one workspace. New tileable
windows open on the focused workspace when PengWM discovers them. To enable
app associations, set `[windows] new_window_placement = "app-rules"`.
In that mode, `apps` entries match bundle ids or display names
case-insensitively, and unlisted apps use the focused workspace.

**ATTENTION:** Existing `apps` entries become active only when app routing is
enabled. The default placement mode is `"current-workspace"`.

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
| `monitor`   | int/string | Optional display affinity (`1` or `"Display Name"`); `None` clones to every monitor |
| `autostart` | list   | Shell commands to run once when this workspace is created (not on session restore) |

The list replaces the defaults entirely — define your own names and count.
Set each entry's `name` to customize workspace naming while keeping app,
monitor, and autostart settings alongside it. Workspaces are created at
startup, so changing the list requires a daemon restart. Switching
(`workspace-N`, global 1-based config order) to a
workspace shown on another monitor focuses that monitor.
`focus-display` / `move-window-to-display` move focus and windows between
monitors; moves always land, even on full workspaces.

```toml
[[workspaces]]
name = "Development"
apps = ["com.apple.dt.Xcode", "com.googlecode.iterm2", "iTerm2", "Code"]
monitor = 1
autostart = ["ghostty"]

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

Workspaces with `monitor` set start on that display (an initial-output hint);
entries without `monitor` start on the primary. Workspaces move freely between
monitors afterwards via switching and display moves. Orphaned workspaces (saved
for a disconnected display) are remapped to the primary on restore — windows
are never dropped. `autostart` runs once per workspace regardless of the hint.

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
- `pengwm clear-session` deletes the saved state so the next launch is fresh.
- `autostart` does **not** run when restoring a session.

## Menubar & Headless Mode

The menu-bar status item runs in-process inside `pengwm` (see [ADR-0011](adr/0011-single-process-menubar-and-pills.md) and [ADR-0012](adr/0012-cpu-drawn-pills-and-headless-fast-path.md)). It lists every workspace and the apps owning windows in it, with the active workspace marked; clicking a workspace switches to it (the menu rebuilds lazily each time it opens). The **Quit PengWM** menu item stops the daemon cleanly and deregisters its LaunchAgent job so nothing respawns it. (`pengwm quit` does the same; restart with a fresh login, `launchctl kickstart gui/$(id -u)/com.pengwm.daemon`, or run `~/.pengwm/bin/pengwm` directly.)

| Key       | Type | Default | Description                                        |
| --------- | ---- | ------- | -------------------------------------------------- |
| `enabled` | bool | `true`  | Whether `pengwm` displays the in-process menubar   |

```toml
[menubar]
enabled = true
```

When **both** `[menubar] enabled = false` and `pill_enabled = false` at startup, `pengwm` runs in **Headless mode** (skipping `NSApplication.run()` to stay at the minimum memory footprint). Enabling `menubar.enabled` or `pill_enabled` after starting in Headless mode requires restarting `pengwm`; toggling either setting while already in **UI mode** applies live on reload.

## Windows

Visibility and lifecycle settings scoped under `[windows]`.

| Key               | Type   | Default        | Description                                                                                   |
| ----------------- | ------ | -------------- | --------------------------------------------------------------------------------------------- |
| `new_window_placement` | string | `"current-workspace"` | New-window routing, either `"current-workspace"` or `"app-rules"` |
| `hidden_strategy` | string | `"bottom_edge"` | Where inactive-workspace windows are parked: `"bottom_edge"` (1×1 at bottom-right, dark clamped strip visible in Mission Control as daemon-down escape hatch) or `"far_offscreen"` (legacy `-100k`, fully invisible) |
| `fullscreen`      | string | `"park"`       | `"park"` frees the tile while fullscreened and returns the window to its home, waiting as a bound overlay when full. `"tile"` keeps the tree slot. |
| `popup_ratio`     | float  | `0.75`         | Share of the usable area a popup overlay takes (clamped to 0.1–1.0). See [Popups](#popups).    |
| `magnify_ratio`   | float  | `0.75`         | Share of the usable area used by `toggle-magnify` (clamped to 0.1–1.0).                         |

```toml
[windows]
hidden_strategy = "bottom_edge" # or "far_offscreen"
fullscreen = "park"             # or "tile"
popup_ratio = 0.75
magnify_ratio = 0.75
```

### Native Spaces

PengWM manages only the first user desktop of each display; later native
Spaces are left untouched (per display, so a first-desktop monitor stays
fully managed while another is away). Fullscreen spaces are exempt. This
is always on and has no config key — see
[ADR-0007](adr/0007-native-space-gate.md). The detector is a read-only
SkyLight query; if it is unavailable the WM fails open and manages every
display.

### Fullscreen

With `fullscreen = "park"` (default), pressing the macOS native-fullscreen
shortcut untitles the window: PengWM removes it from its tree slot (the
remaining windows reflow to fill the space) and remembers which workspace it
came from. Leaving fullscreen returns it there, waiting as a workspace-bound
overlay if the workspace filled up while the window was away.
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

`corner_radius` defaults to the corner radius of the current macOS version so
the bar matches the system chrome:

| macOS version | Default radius |
| ------------- | -------------- |
| 11–15         | `10` pt        |
| Tahoe (26)    | `26` pt        |
| Golden Gate (27) | `20` pt     |

### Themes

Built-in themes: `tokyo-night`, `catppuccin-mocha`, `catppuccin-latte`,
`nord`, `dracula`, `one-dark`, `solarized-dark`, `solarized-light`,
`gruvbox-dark`, `gruvbox-light`, `rose-pine`, `kanagawa`.

Custom themes are TOML files. Drop one in `~/.config/pengwm/themes/` and
reference it by filename (e.g. `theme = "my-theme"` reads
`~/.config/pengwm/themes/my-theme.toml`), or point `theme` at an absolute path.

```toml
background = "#1a1b26"
foreground = "#c0caf5"
accent = "#7aa2f7"
inactive = "#3b4261"
border = "#565f89"
font_size = 12.0
```

Known limitations: the bar renders on the primary display only, is not visible
over fullscreen apps, and enabling it at runtime requires a daemon restart.

## Keybindings

Keybindings are defined in the same config file using
`modifier-key = "action"` syntax.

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
| `workspace-1` .. `workspace-9`                               | Switch to workspace                           |
| `move-window-to-workspace-1` .. `move-window-to-workspace-9` | Move window to workspace                      |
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
  the window, so `prefix, h, h, h` keeps resizing without re-arming.
  One-shot actions (`close`, `quit`, …) fire once and disarm.
- An unmatched key disarms and passes through, so normal typing is never
  swallowed beyond the armed window.

### Key Codes

Letter keys use their QWERTY keycodes. If no keybinding file exists,
a sensible set of defaults is used (see [Getting Started](getting-started.md)).
