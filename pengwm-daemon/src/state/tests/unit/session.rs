use super::*;
use pengwm_core::workspace::Workspace;
use std::collections::BTreeMap;

fn tmp_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("pengwm-session-tests");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn roundtrip_sanitize_and_save() {
    let mut ws = Workspace::new("Dev".into(), 1, (0, 0), (1920, 1080));
    ws.add_window(100, None);
    ws.add_window(200, None);
    ws.toggle_magnify();
    assert_eq!(ws.window_count(), 2);

    let sess = snapshot_from(&[ws], &BTreeMap::from([(1, 0)]), vec![], 10.0, 5.0);
    assert_eq!(sess.workspaces.len(), 1);
    assert_eq!(sess.workspaces[0].window_count(), 0, "windows stripped");
    assert!(
        sess.workspaces[0].magnified.is_none(),
        "magnify never persists"
    );
    assert_eq!(sess.workspaces[0].name, "Dev");

    let path = tmp_path("roundtrip.toml");
    save_to(&sess, &path).unwrap();
    let loaded = load_from(&path).unwrap();
    assert_eq!(loaded.workspaces[0].name, "Dev");
    assert_eq!(loaded.active.get(&1), Some(&0));
}

#[test]
fn corrupt_file_returns_none() {
    let path = tmp_path("corrupt.toml");
    std::fs::write(&path, "not toml [[[ ").unwrap();
    assert!(load_from(&path).is_none());
}

#[test]
fn truncated_session_write_decodes_to_none() {
    // An interrupted save: the process died between writing the tmp
    // file and the rename, and a half document reached disk. It must
    // decode as "no session" — never as a half state to restore.
    let sess = snapshot_from(
        &[Workspace::new("Dev".into(), 1, (0, 0), (1920, 1080))],
        &BTreeMap::from([(1, 0)]),
        vec![],
        10.0,
        5.0,
    );
    let full = toml::to_string_pretty(&sess).unwrap();
    let path = tmp_path("truncated.toml");
    std::fs::write(&path, &full[..full.len() / 2]).unwrap();
    assert!(load_from(&path).is_none());
}

#[test]
fn legacy_file_with_entries_still_loads() {
    // Pre-candidate-1 state.toml files carry `[[entries]]` sections (the
    // stale-entries fork). Unknown fields are ignored on deserialize, so
    // an untouched state file loads and the fork is discarded.
    let ws = Workspace::new("Dev".into(), 1, (0, 0), (1920, 1080));
    let sess = snapshot_from(&[ws], &BTreeMap::from([(1, 0)]), vec![], 10.0, 5.0);
    let mut toml_str = toml::to_string_pretty(&sess).unwrap();
    toml_str.push_str("\n[[entries]]\nname = \"Stale\"\n");
    let path = tmp_path("legacy.toml");
    std::fs::write(&path, toml_str).unwrap();
    let loaded = load_from(&path).expect("legacy session should load");
    assert_eq!(loaded.workspaces[0].name, "Dev");
    assert_eq!(loaded.gap_outer, 10.0);
}

#[test]
fn orphan_remap_example() {
    // Simulate session saved with monitor 2, but only display 1 exists now.
    // The caller (StateManager) remaps, but we ensure sanitize keeps monitor_id.
    let ws = Workspace::new("Browsing".into(), 2, (1920, 0), (1920, 1080));
    let sess = snapshot_from(&[ws], &BTreeMap::from([(2, 0)]), vec![], 10.0, 5.0);
    assert_eq!(sess.workspaces[0].monitor_id, 2);
    assert_eq!(sess.active.get(&2), Some(&0));
}

#[test]
fn roundtrip_persists_placements() {
    let ws = Workspace::new("Dev".into(), 1, (0, 0), (1920, 1080));
    let placements = vec![WindowPlacement {
        bundle: Some("org.mozilla.firefox".into()),
        title: Some("PengWM — Development".into()),
        workspace: "Browsing".into(),
    }];
    let sess = snapshot_from(&[ws], &BTreeMap::from([(1, 0)]), placements, 10.0, 5.0);
    let path = tmp_path("placements-roundtrip.toml");
    save_to(&sess, &path).unwrap();
    let loaded = load_from(&path).unwrap();
    assert_eq!(loaded.placements.len(), 1);
    assert_eq!(loaded.placements[0].workspace, "Browsing");
    assert_eq!(
        loaded.placements[0].bundle.as_deref(),
        Some("org.mozilla.firefox")
    );
}

#[test]
fn string_key_map_roundtrips_edge_keys_and_rejects_non_u32() {
    let ws = Workspace::new("Dev".into(), 1, (0, 0), (1920, 1080));
    let active = BTreeMap::from([(0, 0), (42, 3), (u32::MAX, 7)]);
    let sess = snapshot_from(&[ws], &active, vec![], 10.0, 5.0);
    let toml_str = toml::to_string_pretty(&sess).unwrap();
    let loaded: Session = toml::from_str(&toml_str).unwrap();
    assert_eq!(loaded.active, active);

    let bad_toml = toml_str.replace("42 = 3", "not-a-u32 = 3");
    assert_ne!(bad_toml, toml_str);
    assert!(toml::from_str::<Session>(&bad_toml).is_err());
}

#[test]
fn state_toml_v1_with_legacy_is_focused_deserializes() {
    let mut ws = Workspace::new("Dev".into(), 1, (0, 0), (1920, 1080));
    ws.add_window(101, None);
    let sess = Session::new(vec![ws], BTreeMap::from([(1, 0)]), vec![], 10.0, 5.0);

    // Inject legacy `is_focused = true` into the serialized TOML Window node.
    let toml_str = toml::to_string_pretty(&sess).unwrap();
    let legacy_toml = toml_str.replace("window_id = 101", "window_id = 101\nis_focused = true");
    assert_ne!(legacy_toml, toml_str);
    let loaded_toml: Session =
        toml::from_str(&legacy_toml).expect("legacy state.toml v1 with is_focused must load");
    assert_eq!(
        loaded_toml.workspaces[0].owned_iter().collect::<Vec<_>>(),
        vec![101]
    );
    assert_eq!(loaded_toml.workspaces[0].focused_window_id(), Some(101));

    // Also verify legacy JSON payload containing `"is_focused": true`.
    let json_str = serde_json::to_string(&sess).unwrap();
    let legacy_json =
        json_str.replace("\"window_id\":101", "\"window_id\":101,\"is_focused\":true");
    assert_ne!(legacy_json, json_str);
    let loaded_json: Session =
        serde_json::from_str(&legacy_json).expect("legacy JSON session with is_focused must load");
    assert_eq!(
        loaded_json.workspaces[0].owned_iter().collect::<Vec<_>>(),
        vec![101]
    );
    assert_eq!(loaded_json.workspaces[0].focused_window_id(), Some(101));
}
