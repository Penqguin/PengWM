use super::*;
use crate::adapter::DisplayInfo;
use crate::config::Settings;

fn disp(id: u32, origin: (i32, i32)) -> DisplayInfo {
    DisplayInfo {
        id,
        origin,
        size: (1920, 1080),
    }
}

#[test]
fn assemble_fresh_init_creates_workspaces() {
    let displays = vec![disp(1, (0, 0))];
    let settings = Settings::default();
    let a = assemble(&displays, 1, &settings, None);
    assert!(!a.workspaces.is_empty());
    assert_eq!(a.displays.active().get(&1), Some(&0));
    assert!(!a.use_session);
}

#[test]
fn assemble_headless_fallback() {
    let settings = Settings::default();
    let a = assemble(&[], 1, &settings, None);
    assert_eq!(a.workspaces.len(), 1);
    assert_eq!(a.workspaces[0].name, "ws-1");
}

#[test]
fn assemble_with_session_restores() {
    let displays = vec![disp(1, (0, 0))];
    let mut ws = pengwm_core::workspace::Workspace::new("Dev".into(), 1, (0, 0), (1920, 1080));
    ws.add_window(100, None);
    ws.toggle_magnify();
    let mut sess_ws = crate::state::session::sanitize_workspace(&ws);
    // sanitize strips windows + magnify; emulate a session carrying a preset
    sess_ws.preset_index = 0;
    let sess = Session::new(
        vec![sess_ws],
        std::collections::BTreeMap::from([(1, 0)]),
        vec![],
        15.0,
        7.0,
    );
    let settings = Settings::default();
    let a = assemble(&displays, 1, &settings, Some(&sess));
    assert!(a.use_session);
    assert_eq!(a.gap_outer, 15.0);
    assert_eq!(a.workspaces[0].preset_index, 0);
    assert!(a.workspaces[0].magnified.is_none());
}

#[test]
fn assemble_session_new_output_receives_a_real_workspace() {
    // Regression: the AirPlay-extended-display session restore. The
    // session was saved on one display; at boot a second output exists.
    // The old fallback (`insert(new_output, 0)`) told the active map the
    // new output shows workspace 0 — but workspace 0's monitor_id and
    // geometry stayed on its output, so every layout write landed on the
    // built-in while the map claimed both outputs showed workspace 0.
    // Now the first hidden workspace is re-pointed at the new output.
    let displays = vec![
        disp(1, (0, 0)),
        DisplayInfo {
            id: 4,
            origin: (1800, 134),
            size: (1180, 820),
        },
    ];
    // Two saved workspaces, both assigned to display 1 (they were saved
    // on a one-display machine). Workspace 1 is hidden.
    let ws0 = pengwm_core::workspace::Workspace::new("Dev".into(), 1, (0, 0), (1920, 1080));
    let ws1 = pengwm_core::workspace::Workspace::new("Browse".into(), 1, (0, 0), (1920, 1080));
    let sess = Session::new(
        vec![ws0, ws1],
        std::collections::BTreeMap::from([(1, 0)]),
        vec![],
        10.0,
        5.0,
    );
    let settings = Settings::default();
    let a = assemble(&displays, 1, &settings, Some(&sess));
    assert_eq!(
        a.displays.active().get(&4),
        Some(&1),
        "new output shows the first hidden workspace"
    );
    assert_eq!(
        a.workspaces[1].monitor_id, 4,
        "the shown workspace is re-pointed at the new output"
    );
    assert_eq!(a.workspaces[1].monitor_size(), (1180, 820));
    assert_eq!(a.workspaces[1].monitor_origin(), (1800, 134));
    // Both outputs show distinct workspaces.
    assert_eq!(a.displays.active().get(&1), Some(&0));
}

#[test]
fn assemble_session_extra_output_beyond_pool_stays_unmanaged() {
    // One saved workspace is visible on the primary; a second output
    // exists but the pool has nothing hidden. The extra output gets no
    // active entry (rather than a lie: both outputs claiming workspace 0
    // whose geometry belongs to the other).
    let displays = vec![
        disp(1, (0, 0)),
        DisplayInfo {
            id: 4,
            origin: (1800, 134),
            size: (1180, 820),
        },
    ];
    let ws0 = pengwm_core::workspace::Workspace::new("Dev".into(), 1, (0, 0), (1920, 1080));
    let sess = Session::new(
        vec![ws0],
        std::collections::BTreeMap::from([(1, 0)]),
        vec![],
        10.0,
        5.0,
    );
    let settings = Settings::default();
    let a = assemble(&displays, 1, &settings, Some(&sess));
    assert!(!a.displays.active().contains_key(&4));
    assert_eq!(
        a.workspaces[0].monitor_id, 1,
        "the one workspace keeps its real output"
    );
}

#[test]
fn assemble_session_never_shadows_config_entries() {
    // The stale-entries fork (the workspace-walks-back-to-1 bug): a
    // state.toml saved by an older binary used to pin its app routing
    // forever — new default/config apps (Firefox Developer Edition)
    // never reached routing, and the stale list re-saved itself on
    // every quit. Config owns routing; the session carries only
    // dynamic state and can never shadow it.
    let displays = vec![disp(1, (0, 0))];
    let ws = pengwm_core::workspace::Workspace::new("Browsing".into(), 1, (0, 0), (1920, 1080));
    let sess = Session::new(
        vec![ws],
        std::collections::BTreeMap::from([(1, 0)]),
        vec![],
        10.0,
        5.0,
    );
    let settings = Settings {
        workspaces: vec![WorkspaceEntry {
            name: "Browsing".into(),
            apps: vec!["org.mozilla.firefoxdeveloperedition".into()],
            monitor: None,
            autostart: vec![],
        }],
        ..Settings::default()
    };
    let a = assemble(&displays, 1, &settings, Some(&sess));
    assert!(a.use_session);
    assert_eq!(a.entries.len(), 1);
    assert!(
        a.entries[0]
            .apps
            .contains(&"org.mozilla.firefoxdeveloperedition".to_string()),
        "session restore must not shadow config routing entries"
    );
}

#[test]
fn assemble_session_orphan_remapped() {
    let displays = vec![disp(1, (0, 0))];
    let ws = pengwm_core::workspace::Workspace::new("Browsing".into(), 2, (1920, 0), (1920, 1080));
    let sess = Session::new(
        vec![ws],
        std::collections::BTreeMap::from([(2, 0)]),
        vec![],
        10.0,
        5.0,
    );
    let settings = Settings::default();
    let a = assemble(&displays, 1, &settings, Some(&sess));
    assert_eq!(a.workspaces[0].monitor_id, 1, "orphan remapped to primary");
}
