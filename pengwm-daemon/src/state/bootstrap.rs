use crate::config::{default_workspaces, Settings, WorkspaceEntry};
use crate::state::display::DisplaySet;
use crate::state::session::Session;
use pengwm_core::workspace::Workspace;

use crate::adapter::DisplayInfo;

/// Result of pure workspace/display assembly. Caller (StateManager) owns
/// `Vec<Workspace>` mutation and `Router` creation; this just
/// decides which workspaces exist, where they are, and what gaps to use.
/// No file I/O, no process spawning, no `cfg(test)` — I/O seam is the
/// function argument.
pub struct Assembled {
    pub workspaces: Vec<Workspace>,
    pub displays: DisplaySet,
    pub gap_outer: f64,
    pub gap_inner: f64,
    pub entries: Vec<WorkspaceEntry>,
    pub use_session: bool,
}

/// Upgrade the shipped five-name default session to the current numbered
/// defaults. User-defined workspace names remain stable and untouched.
pub fn migrate_legacy_default_session(session: &mut Session, settings: &Settings) {
    const OLD_NAMES: [&str; 5] = ["Development", "Browsing", "Notes", "Music", "Messaging"];
    let entries = if settings.workspaces.is_empty() {
        default_workspaces()
    } else {
        settings.workspaces.clone()
    };
    if entries.len() != 8
        || entries
            .iter()
            .enumerate()
            .any(|(i, entry)| entry.name != format!("ws-{}", i + 1))
        || session.workspaces.len() != OLD_NAMES.len()
        || session
            .workspaces
            .iter()
            .zip(OLD_NAMES)
            .any(|(workspace, old_name)| workspace.name != old_name)
    {
        return;
    }

    for (workspace, entry) in session.workspaces.iter_mut().zip(&entries) {
        workspace.name.clone_from(&entry.name);
    }
    let Some(template) = session.workspaces.first() else {
        return;
    };
    let (monitor_id, origin, size) = (
        template.monitor_id,
        template.monitor_origin(),
        template.monitor_size(),
    );
    for entry in entries.iter().skip(session.workspaces.len()) {
        session
            .workspaces
            .push(Workspace::new(entry.name.clone(), monitor_id, origin, size));
    }

    let remap_name = |name: &mut String| {
        if let Some(index) = OLD_NAMES
            .iter()
            .position(|old_name| name.as_str() == *old_name)
        {
            *name = entries[index].name.clone();
        }
    };
    for placement in &mut session.placements {
        remap_name(&mut placement.workspace);
    }
    for placement in &mut session.live_windows {
        remap_name(&mut placement.workspace);
    }
}

/// Pure assembly: from display infos + settings + optional session, produce
/// the workspace vec, display set, and gaps. No `OsAdapter` needed beyond
/// the display infos slice (already queried by caller). Entries always
/// resolve from `Settings` — routing is a config-owned birth decision, so a
/// session never shadows it (Config owns routing; the Session owns only
/// dynamic state). Historically the session forked entries from here, and a
/// state.toml written by an older binary pinned stale app routing forever.
pub fn assemble(
    display_infos: &[DisplayInfo],
    primary_id: u32,
    settings: &Settings,
    maybe_session: Option<&Session>,
) -> Assembled {
    let use_session = maybe_session.is_some_and(|sess| !sess.workspaces.is_empty());
    let entries = if settings.workspaces.is_empty() {
        default_workspaces()
    } else {
        settings.workspaces.clone()
    };

    let mut displays = DisplaySet::with_max_tiles(entries.clone(), settings.max_tiles);
    let mut workspaces = Vec::new();

    if use_session {
        let sess = maybe_session.unwrap();
        // Migrate pre-global-pool sessions: one tree per name (first wins).
        // Membership, geometry and seats are NOT decided here: after
        // restoring only the session-saved seats whose display still exists,
        // everything else — orphan remap, missing seats, stale geometry —
        // goes through `DisplaySet::sync_with`, the one owner of seat
        // assignment. A session saved on one display must never tell the
        // active map a boot-time output shows workspace 0 while workspace
        // 0's geometry stays on the old display (the AirPlay bug).
        let mut seen = std::collections::HashSet::new();
        for ws in &sess.workspaces {
            if !seen.insert(ws.name.clone()) {
                continue;
            }
            workspaces.push(ws.clone());
        }
        for (mon_id, idx) in &sess.active {
            if display_infos.iter().any(|d| d.id == *mon_id) && *idx < workspaces.len() {
                displays.active_mut().insert(*mon_id, *idx);
            }
        }
        displays.sync_with(&mut workspaces, display_infos, primary_id);
        // Focused output: primary when live, else first active.
        if display_infos.iter().any(|d| d.id == primary_id) {
            displays.set_focused_output(primary_id);
        } else if let Some(&mon) = displays.active().keys().next() {
            displays.set_focused_output(mon);
        }
    } else {
        displays.init_workspaces(&mut workspaces, display_infos, primary_id);
    }

    // Headless fallback when no displays (tests)
    if workspaces.is_empty() {
        let pid = display_infos.first().map(|d| d.id).unwrap_or(1);
        let origin = display_infos.first().map(|d| d.origin).unwrap_or((0, 0));
        workspaces.push(Workspace::new("ws-1".into(), pid, origin, (1920, 1080)));
        displays.active_mut().insert(pid, 0);
    }

    let (gap_outer, gap_inner) = if use_session {
        let sess = maybe_session.unwrap();
        // The session snapshot owns the boot-time gaps while
        // `restore_last_session` is on — named out loud, because "gap
        // config edits do nothing until reload" is exactly the sort of
        // silently-won precedence the config lore should never repeat.
        if (sess.gap_outer - settings.gap_outer as f64).abs() > f64::EPSILON
            || (sess.gap_inner - settings.gap_inner as f64).abs() > f64::EPSILON
        {
            log::info!(
                "Session gaps ({:.0}/{:.0}) win over config gaps ({}/{}) at boot — `pengwm reload-config` applies the config ones.",
                sess.gap_outer,
                sess.gap_inner,
                settings.gap_outer,
                settings.gap_inner
            );
        }
        (sess.gap_outer, sess.gap_inner)
    } else {
        (
            settings.gap_outer.max(0) as f64,
            settings.gap_inner.max(0) as f64,
        )
    };

    Assembled {
        workspaces,
        displays,
        gap_outer,
        gap_inner,
        entries,
        use_session,
    }
}

/// Spawn autostart commands for fresh init (not session restore). One run per
/// global workspace regardless of its `monitor` hint (#4/Q16): the hint is
/// placement, not a spawn gate, so undocked launches stay reproducible.
/// Returns the spawned child handles so `StateManager` reaps them via
/// `try_wait()` on the 2 s sweep without spawning reaper threads.
/// No-op when `use_session` is true.
pub fn maybe_autostart(entries: &[WorkspaceEntry], use_session: bool) -> Vec<std::process::Child> {
    if use_session {
        return Vec::new();
    }
    let mut children = Vec::new();
    // cfg(test) guard is now on the caller — this function is pure spawning
    // and can be tested by passing empty entries.
    for entry in entries {
        if entry.autostart.is_empty() {
            continue;
        }
        for cmd in &entry.autostart {
            log::info!("Autostart for workspace '{}': {}", entry.name, cmd);
            match std::process::Command::new("sh").arg("-c").arg(cmd).spawn() {
                Ok(child) => children.push(child),
                Err(e) => {
                    log::warn!(
                        "Failed to autostart '{}' for workspace '{}': {}",
                        cmd,
                        entry.name,
                        e
                    );
                }
            }
        }
    }
    children
}

#[cfg(test)]
mod tests {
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
        let ws =
            pengwm_core::workspace::Workspace::new("Browsing".into(), 2, (1920, 0), (1920, 1080));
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
}
