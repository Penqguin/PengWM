pub mod keybinds;
pub mod loader;
pub mod watcher;

pub use pengwm_core::config::config_file_path;
use serde::{Deserialize, Serialize};

/// Where hidden windows are parked when a workspace is not visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HiddenStrategy {
    /// Bottom-right 1×1 clamped to a dark title-bar strip (daemon-down escape hatch).
    #[default]
    BottomEdge,
    /// Far offscreen -100k,0,0 fully invisible (legacy).
    FarOffscreen,
}

/// What the daemon does with a native-fullscreen window. `park` removes it
/// from the tree while it is fullscreen and re-tiles its workspace around
/// it; on unfullscreen it reveals back through the normal funnel into its
/// remembered (or next-with-capacity) workspace. `tile` is the legacy
/// behavior: the tree keeps the window and macOS refuses its geometry
/// writes (absorbed by the pin backoff).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FullscreenStrategy {
    /// Leave the tree while fullscreen; reveal back on unfullscreen.
    #[default]
    Park,
    /// Keep the tree slot (legacy; writes are refused and pinned).
    Tile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum NewWindowPlacement {
    #[default]
    CurrentWorkspace,
    AppRules,
}

/// Window lifecycle / visibility settings scoped under `[windows]` in TOML.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsConfig {
    #[serde(default)]
    pub new_window_placement: NewWindowPlacement,
    #[serde(default)]
    pub hidden_strategy: HiddenStrategy,
    /// Fullscreen window handling: `park` (default) untitles native
    /// fullscreen windows and reveals them on exit; `tile` keeps the legacy
    /// behavior.
    #[serde(default)]
    pub fullscreen: FullscreenStrategy,
    /// Share of the usable area a popup overlay takes (0.1–1.0, clamped at
    /// use). Workspace-bound popups — dialogs, floating panels, restricted
    /// apps — render centered at this ratio; magnify keeps its own 0.75.
    #[serde(default = "default_popup_ratio")]
    pub popup_ratio: f64,
    /// Share of the usable area the magnified window takes (0.1–1.0,
    /// clamped at use).
    #[serde(default = "default_magnify_ratio")]
    pub magnify_ratio: f64,
    /// Bundles whose every window is untracked — never tiled, never parked,
    /// on top across workspace switches until the user closes them
    /// (ADR-0002). Matched like `restricted_apps` (bundle id or app name,
    /// case-insensitive). Default: System Settings, Calculator, Photo Booth.
    #[serde(default = "default_float_apps")]
    pub float_apps: Vec<String>,
    /// The structural overlay gate: a window whose CG window level is not
    /// the normal level classifies untracked at creation, whatever its
    /// subrole (ADR-0002). Default on; set false to fall back to
    /// subrole-only classification.
    #[serde(default = "default_true")]
    pub float_level_overlays: bool,
}

impl WindowsConfig {
    #[cfg(test)]
    pub fn with_float_apps(apps: Vec<String>) -> Self {
        Self {
            float_apps: apps,
            ..Self::default()
        }
    }
}

fn default_float_apps() -> Vec<String> {
    vec![
        "com.apple.systempreferences".into(),
        "System Settings".into(),
        "com.apple.calculator".into(),
        "Calculator".into(),
        "com.apple.PhotoBooth".into(),
        "Photo Booth".into(),
    ]
}

/// The permanent ignore layer for games: always applied for every user,
/// independent of (and merged into) the user's `[windows] float_apps`
/// config. Games and game clients are the worst possible tiling victims —
/// fullscreen canvas windows, anti-cheat-sensitive singletons, input such
/// a category grabs — so they route untracked the same way ADR-0002
/// float apps do. Entries match case-insensitively against the bundle id
/// OR the application display name (the same matching the config doc
/// already promises), so a game whose bundle is non-canonical still
/// lands. Curated rather than exhaustive; the user list covers the tail.
pub const BUILTIN_GAME_FLOAT_APPS: &[&str] = &[
    // ---- launchers / clients ----
    "com.valvesoftware.steam",
    "Steam",
    "com.epicgames.EpicGamesLauncher",
    "Epic Games",
    "Epic Games Launcher",
    "com.gog.galaxy",
    "GOG Galaxy",
    "net.battle.client",
    "Battle.net",
    "Riot Client",
    "com.riotgames.riotclient",
    "com.ea.eapp",
    "EA app",
    "EA",
    "Origin",
    "com.ea.origin",
    "Ubisoft Connect",
    "com.ubisoft.connect",
    "Amazon Games",
    "Rockstar Games",
    "Heroic Games Launcher",
    "com.heroicgameslauncher.hgl",
    "GeForce NOW",
    "com.nvidia.geforcenow",
    "Moonlight",
    "com.caspar.moonlight",
    "Prism Launcher",
    // ---- runners / compatibility layers ----
    "Whisky",
    "com.isaacmarovitz.whisky",
    "CrossOver",
    "com.codeweavers.crossover",
    "PlayCover",
    "com.playcover.playcover",
    // ---- widely-installed native games ----
    "World of Warcraft",
    "Diablo IV",
    "Hearthstone",
    "StarCraft II",
    "Minecraft",
    "Minecraft Launcher",
    "Baldur's Gate 3",
    "Civilization VI",
];

impl Default for WindowsConfig {
    fn default() -> Self {
        Self {
            new_window_placement: NewWindowPlacement::default(),
            hidden_strategy: HiddenStrategy::default(),
            fullscreen: FullscreenStrategy::default(),
            popup_ratio: default_popup_ratio(),
            magnify_ratio: default_magnify_ratio(),
            float_apps: default_float_apps(),
            float_level_overlays: true,
        }
    }
}

fn default_popup_ratio() -> f64 {
    pengwm_core::workspace::POPUP_RATIO_DEFAULT
}

fn default_magnify_ratio() -> f64 {
    pengwm_core::workspace::MAGNIFY_RATIO_DEFAULT
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_gap")]
    pub gap_outer: i32,
    #[serde(default = "default_gap_inner")]
    pub gap_inner: i32,
    #[serde(default = "default_max_tiles")]
    pub max_tiles: usize,
    #[serde(default)]
    pub restricted_apps: Vec<String>,
    #[serde(default)]
    pub menubar: MenubarConfig,
    #[serde(default)]
    pub windows: WindowsConfig,
    /// The named workspaces created on every monitor at startup, in order.
    /// Windows launched by an app listed in an entry's `apps` are routed into
    /// that workspace. Defaults to eight numbered workspaces.
    #[serde(default = "default_workspaces")]
    pub workspaces: Vec<WorkspaceEntry>,
    /// When true, restore the last session (layout/focus/monitor affinity)
    /// from `~/.local/share/pengwm/state.toml` on startup. When false, always
    /// start from config defaults.
    #[serde(default = "default_true")]
    pub restore_last_session: bool,
    /// When true, switching workspaces focuses the first (leftmost/topmost)
    /// window in the destination workspace. When false (default), the last
    /// focused window is preserved (MRU).
    #[serde(default)]
    pub focus_first_on_switch: bool,
    #[serde(default = "default_true")]
    pub pill_enabled: bool,
    #[serde(default = "default_pill_duration_ms")]
    pub pill_duration_ms: u64,
    /// Share of the split the first window takes in the `main-horizontal` /
    /// `main-vertical` presets. Clamped to 0.2–0.8 at use.
    #[serde(default = "default_main_ratio")]
    pub main_ratio: f64,
    /// Chord that arms the tmux-style prefix window, e.g. `"alt-space"`.
    #[serde(default = "default_prefix")]
    pub prefix: String,
    /// How long the prefix stays armed for follow-ups, in milliseconds.
    #[serde(default = "default_prefix_timeout_ms")]
    pub prefix_timeout_ms: u64,
}

/// Top-level `Settings` keys whose TOML values are strings.
///
/// The top-level keybind scraper skips non-string TOML values automatically,
/// so only string settings can collide with `key = "action"` rows. Keep in
/// sync with `Settings` (verified by
/// `config::keybinds::tests::settings_default_serializes_without_keybind_collision`).
pub(crate) const TOP_LEVEL_STRING_SETTING_KEYS: &[&str] = &["prefix"];

/// One named workspace and the apps (by bundle id or app name) whose windows
/// should be routed into it. `apps` is matched case-insensitively against each
/// app's bundle id, falling back to its display name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub name: String,
    #[serde(default)]
    pub apps: Vec<String>,
    /// Optional monitor affinity. When set, the workspace is only created on
    /// that monitor (by numeric id or display name). `None` means cloned to
    /// every monitor (back-compat).
    #[serde(default)]
    pub monitor: Option<MonitorRef>,
    /// Optional autostart commands spawned once when the workspace is created.
    #[serde(default)]
    pub autostart: Vec<String>,
}

/// Monitor affinity for a workspace — numeric id or display name.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MonitorRef {
    Index(u32),
    Name(String),
}

pub fn default_workspaces() -> Vec<WorkspaceEntry> {
    vec![
        WorkspaceEntry {
            name: "ws-1".into(),
            apps: vec![
                "com.apple.dt.Xcode".into(),
                "com.googlecode.iterm2".into(),
                "com.microsoft.VSCode".into(),
                "com.apple.Terminal".into(),
                "ghostty".into(),
                "com.warp.Warp".into(),
                "Xcode".into(),
                "iTerm2".into(),
                "Code".into(),
                "Terminal".into(),
                "Ghostty".into(),
                "Warp".into(),
                "kitty".into(),
                "Alacritty".into(),
                "zed".into(),
            ],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "ws-2".into(),
            apps: vec![
                "com.apple.Safari".into(),
                "com.google.Chrome".into(),
                "org.mozilla.firefox".into(),
                "org.mozilla.firefoxdeveloperedition".into(),
                "company.thebrowser.Browser".into(),
                "com.microsoft.edgemac".into(),
                "com.brave.Browser".into(),
                "Safari".into(),
                "Chrome".into(),
                "Firefox".into(),
                "Firefox Developer Edition".into(),
                "Arc".into(),
                "Edge".into(),
                "Brave".into(),
                "Opera".into(),
            ],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "ws-3".into(),
            apps: vec![
                "com.apple.Notes".into(),
                "md.obsidian".into(),
                "com.github.notion".into(),
                "Notes".into(),
                "Obsidian".into(),
                "Notion".into(),
            ],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "ws-4".into(),
            apps: vec![
                "com.apple.Music".into(),
                "com.spotify.client".into(),
                "Music".into(),
                "Spotify".into(),
            ],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "ws-5".into(),
            apps: vec![
                "com.apple.MobileSMS".into(),
                "com.apple.iChat".into(),
                "com.tinyspeck.slackmacgap".into(),
                "com.hnc.Discord".into(),
                "com.whatsapp.WhatsApp".into(),
                "com.tencent.xinWeChat".into(),
                "Messages".into(),
                "Slack".into(),
                "Discord".into(),
                "WhatsApp".into(),
                "WeChat".into(),
                "Telegram".into(),
            ],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "ws-6".into(),
            apps: vec![],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "ws-7".into(),
            apps: vec![],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "ws-8".into(),
            apps: vec![],
            monitor: None,
            autostart: vec![],
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MenubarConfig {
    /// Whether the daemon spawns `pengwm-menubar` (the status-bar icon whose
    /// menu lists workspaces and the app names inside them).
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl Default for MenubarConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

fn default_gap() -> i32 {
    10
}

fn default_gap_inner() -> i32 {
    5
}

fn default_max_tiles() -> usize {
    4
}

fn default_main_ratio() -> f64 {
    0.6
}

fn default_prefix() -> String {
    "alt-space".into()
}

fn default_prefix_timeout_ms() -> u64 {
    1000
}

fn default_pill_duration_ms() -> u64 {
    500
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            gap_outer: default_gap(),
            gap_inner: default_gap_inner(),
            max_tiles: default_max_tiles(),
            restricted_apps: Vec::new(),
            menubar: MenubarConfig::default(),
            windows: WindowsConfig::default(),
            workspaces: default_workspaces(),
            restore_last_session: true,
            focus_first_on_switch: false,
            pill_enabled: true,
            pill_duration_ms: default_pill_duration_ms(),
            main_ratio: default_main_ratio(),
            prefix: default_prefix(),
            prefix_timeout_ms: default_prefix_timeout_ms(),
        }
    }
}
