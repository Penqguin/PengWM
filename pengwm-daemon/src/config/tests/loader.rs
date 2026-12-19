use super::*;
use std::io::Write;

use pengwm_core::command::Command;
use pengwm_core::tree::Direction;

fn temp_config(name: &str, contents: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "pengwm-loader-test-{}-{}",
        std::process::id(),
        name
    ));
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(contents.as_bytes()).unwrap();
    path
}

/// The regression this exists for: the reload path used to extract
/// ONLY a `[keybinds]` section, so a documented top-level
/// `alt-h = "focus-left"` file — the docs' primary convention —
/// silently reloaded as default keybinds.
#[test]
fn top_level_keybinds_survive_the_decode() {
    let path = temp_config(
        "toplevel.toml",
        r#"
gap_outer = 5
alt-h = "focus-left"
alt-1 = "workspace-1"
"#,
    );
    let (settings, keybinds) = load_from(&path).expect("a valid file decodes fully");
    assert_eq!(settings.gap_outer, 5);
    let bindings = &keybinds.bindings;
    assert!(
        bindings.iter().any(|b| b.action
            == Command::Focus {
                direction: Direction::Left
            }),
        "top-level alt-h = focus-left decoded"
    );
    assert_eq!(
        bindings
            .iter()
            .find(|b| matches!(b.action, Command::Workspace { .. }))
            .map(|b| matches!(b.action, Command::Workspace { id: 1 })),
        Some(true),
        "top-level alt-1 = workspace-1 decoded"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn keybinds_section_and_top_level_merge() {
    let path = temp_config(
        "merged.toml",
        r#"
gap_outer = 5
alt-h = "focus-left"

[keybinds]
alt-j = "focus-down"
"#,
    );
    let (_, keybinds) = load_from(&path).expect("both shapes decode");
    assert!(
        keybinds.bindings.iter().any(|b| b.action
            == Command::Focus {
                direction: Direction::Left
            }),
        "the top-level row decoded"
    );
    assert!(
        keybinds.bindings.iter().any(|b| b.action
            == Command::Focus {
                direction: Direction::Down
            }),
        "the [keybinds] row decoded"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn malformed_toml_is_an_error_not_saved_defaults() {
    let path = temp_config("broken.toml", "gap_outer = = = 5");
    assert!(load_from(&path).is_err(), "reload must see the error");
    // The startup shape defaults — but its recovery is recoverable
    // (`resolve`), never a quiet private re-read.
    let (settings, _) = resolve_from(&path);
    assert_eq!(settings.gap_outer, 10, "defaults carry the built-in gap");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn keybindless_file_still_carries_the_default_set() {
    // The decode regression: a present-but-keybindless file returned
    // an empty binding list, and every default chord went from
    // "matched" to pass-through (the user's alt-1..4 stopped
    // switching workspaces once the gap-only config landed). A file
    // that never speaks a keybind gets the built-in set, like a
    // missing file.
    let path = temp_config("gaps-only.toml", "gap_outer = 5\n");
    let (_, keybinds) = load_from(&path).expect("a valid file decodes");
    assert!(
        keybinds
            .bindings
            .iter()
            .any(|b| matches!(b.action, Command::Workspace { id: 1 })),
        "a present keybindless file must carry the built-in default set"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn top_level_prefix_setting_loads_cleanly_alongside_keybinds() {
    let path = temp_config(
        "prefix-and-keybind.toml",
        r#"
prefix = "ctrl-b"
prefix_timeout_ms = 1500
gap_outer = 5
alt-h = "focus-left"
"#,
    );
    let (settings, keybinds) = load_from(&path).expect("top-level prefix must not fail scrape");
    assert_eq!(settings.prefix, "ctrl-b");
    assert_eq!(settings.prefix_timeout_ms, 1500);
    assert_eq!(keybinds.bindings.len(), 1);
    assert_eq!(
        keybinds.bindings[0].action,
        Command::Focus {
            direction: Direction::Left
        }
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn top_level_prefix_setting_without_custom_keybinds_keeps_defaults() {
    let path = temp_config("prefix-only.toml", "prefix = \"ctrl-b\"\n");
    let (settings, keybinds) =
        load_from(&path).expect("prefix-only config must not fail keybind scrape");
    assert_eq!(settings.prefix, "ctrl-b");
    assert!(
        keybinds
            .bindings
            .iter()
            .any(|b| matches!(b.action, Command::Workspace { id: 1 })),
        "prefix-only file must carry the built-in default keybind set"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn missing_file_is_defaults_and_keybind_defaults() {
    let path =
        std::env::temp_dir().join(format!("pengwm-loader-missing-{}.toml", std::process::id()));
    let (settings, keybinds) = load_from(&path).expect("clean-install state");
    assert_eq!(settings.gap_outer, 10);
    assert!(
        !keybinds.bindings.is_empty(),
        "defaults carry the built-in keybind set"
    );
}

#[test]
fn typed_settings_do_not_kill_the_keybind_table() {
    let path = temp_config(
        "typed-settings.toml",
        r#"
gap_outer = 5
restricted_apps = ["com.apple.systempreferences"]

cmd-h = "focus-left"
"#,
    );
    let (settings, keybinds) = load_from(&path).expect("typed settings load cleanly");
    assert_eq!(settings.gap_outer, 5);
    assert_eq!(
        settings.restricted_apps,
        vec!["com.apple.systempreferences".to_string()]
    );
    assert_eq!(keybinds.bindings.len(), 1);
    assert_eq!(
        keybinds.bindings[0].action,
        Command::Focus {
            direction: Direction::Left
        }
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn full_settings_shape_decodes_with_exact_values_and_defaults() {
    let path = temp_config(
        "full-settings.toml",
        r#"
gap_outer = 12
gap_inner = 8
max_tiles = 6
restricted_apps = ["com.example.App"]
restore_last_session = false
focus_first_on_switch = true
pill_enabled = false
pill_duration_ms = 750
locked_indicator = false
main_ratio = 0.7
prefix = "ctrl-a"
prefix_timeout_ms = 2000
alt-h = "focus-left"

[menubar]
enabled = false

[windows]
new_window_placement = "app-rules"
hidden_strategy = "far_offscreen"
fullscreen = "tile"
popup_ratio = 0.8
magnify_ratio = 0.9
float_apps = ["Calculator"]
float_level_overlays = false

[[workspaces]]
name = "Code"
apps = ["ghostty"]
monitor = 1
autostart = ["open -a Ghostty"]

[[workspaces]]
name = "Web"
apps = ["Safari"]
monitor = "Built-in Retina Display"
"#,
    );
    let (settings, keybinds) = load_from(&path).expect("full settings shape decodes");
    assert_eq!(settings.gap_outer, 12);
    assert_eq!(settings.gap_inner, 8);
    assert_eq!(settings.max_tiles, 6);
    assert_eq!(settings.restricted_apps, vec!["com.example.App"]);
    assert!(!settings.restore_last_session);
    assert!(settings.focus_first_on_switch);
    assert!(!settings.pill_enabled);
    assert_eq!(settings.pill_duration_ms, 750);
    assert!(!settings.locked_indicator);
    assert!((settings.main_ratio - 0.7).abs() < f64::EPSILON);
    assert_eq!(settings.prefix, "ctrl-a");
    assert_eq!(settings.prefix_timeout_ms, 2000);
    assert!(!settings.menubar.enabled);
    assert_eq!(
        settings.windows.new_window_placement,
        crate::config::NewWindowPlacement::AppRules
    );
    assert_eq!(
        settings.windows.hidden_strategy,
        crate::config::HiddenStrategy::FarOffscreen
    );
    assert_eq!(
        settings.windows.fullscreen,
        crate::config::FullscreenStrategy::Tile
    );
    assert!((settings.windows.popup_ratio - 0.8).abs() < f64::EPSILON);
    assert!((settings.windows.magnify_ratio - 0.9).abs() < f64::EPSILON);
    assert_eq!(settings.windows.float_apps, vec!["Calculator"]);
    assert!(!settings.windows.float_level_overlays);
    assert_eq!(settings.workspaces.len(), 2);
    assert_eq!(settings.workspaces[0].name, "Code");
    assert!(matches!(
        settings.workspaces[0].monitor,
        Some(crate::config::MonitorRef::Index(1))
    ));
    assert_eq!(settings.workspaces[0].autostart, vec!["open -a Ghostty"]);
    assert!(matches!(
        &settings.workspaces[1].monitor,
        Some(crate::config::MonitorRef::Name(n)) if n == "Built-in Retina Display"
    ));
    assert_eq!(keybinds.bindings.len(), 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn default_settings_keys_do_not_collide_with_keybinds() {
    let toml_str = r#"
gap_outer = 10
gap_inner = 5
max_tiles = 4
restricted_apps = []
restore_last_session = true
focus_first_on_switch = false
pill_enabled = true
pill_duration_ms = 500
locked_indicator = true
main_ratio = 0.6
prefix = "alt-space"
prefix_timeout_ms = 1000

[menubar]
enabled = true

[windows]
new_window_placement = "current-workspace"
hidden_strategy = "bottom_edge"
fullscreen = "park"
popup_ratio = 0.75
magnify_ratio = 0.75
float_apps = ["Calculator"]
float_level_overlays = true

[[workspaces]]
name = "ws-1"
apps = ["Ghostty"]
"#;
    let path = temp_config("default-keys.toml", toml_str);
    let (settings, keybinds) =
        load_from(&path).expect("default settings keys must never collide with keybinds");
    assert_eq!(settings.prefix, "alt-space");
    assert_eq!(settings.gap_outer, 10);
    assert!(settings.locked_indicator);
    assert!(
        keybinds
            .bindings
            .iter()
            .any(|b| matches!(b.action, Command::Workspace { id: 1 })),
        "keybindless settings file carries default keybinds"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn locked_indicator_defaults_to_true_when_omitted() {
    let path = temp_config("locked-indicator-default.toml", "gap_outer = 10\n");
    let (settings, _) = load_from(&path).expect("omitted locked_indicator decodes");
    assert!(settings.locked_indicator);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn invalid_settings_and_keybinds_report_errors() {
    for (name, contents) in [
        ("bad-gap.toml", "gap_outer = \"not-a-number\""),
        ("bad-prefix.toml", "prefix = 123"),
        (
            "bad-placement.toml",
            "[windows]\nnew_window_placement = \"other\"",
        ),
        ("bad-workspace.toml", "[[workspaces]]\napps = [\"Safari\"]"),
        ("bad-keybinds-type.toml", "keybinds = \"focus-left\""),
        ("bad-keybinds-int.toml", "keybinds = 123"),
        ("bad-keybinds-entry.toml", "[keybinds]\nalt-h = 123"),
        (
            "bad-keybinds-action.toml",
            "[keybinds]\nalt-h = \"bogus-action\"",
        ),
        ("bad-top-action.toml", "alt-h = \"bogus-action\""),
        ("bad-top-key.toml", "alt-foobar = \"focus-left\""),
    ] {
        let path = temp_config(name, contents);
        assert!(load_from(&path).is_err(), "{name} should fail load_from");
        let (settings, keybinds) = resolve_from(&path);
        assert_eq!(
            settings.gap_outer, 10,
            "{name} resolve_from falls back to defaults"
        );
        assert!(
            !keybinds.bindings.is_empty(),
            "{name} resolve_from falls back to default keybinds"
        );
        let _ = std::fs::remove_file(&path);
    }
}
