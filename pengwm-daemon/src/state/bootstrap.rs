use crate::config::{default_workspaces, Settings, WorkspaceEntry};
use crate::state::display::DisplaySet;
use crate::state::session::Session;
use pengwm_core::workspace::Workspace;

use crate::adapter::DisplayInfo;

/// Result of pure workspace/display assembly (no file I/O or process spawning).
pub struct Assembled {
    pub workspaces: Vec<Workspace>,
    pub displays: DisplaySet,
    pub gap_outer: f64,
    pub gap_inner: f64,
    pub entries: Vec<WorkspaceEntry>,
    pub use_session: bool,
}

fn resolved_entries(settings: &Settings) -> Vec<WorkspaceEntry> {
    if settings.workspaces.is_empty() {
        default_workspaces()
    } else {
        settings.workspaces.clone()
    }
}

/// Upgrade the shipped five-name default session to the current numbered
/// defaults. User-defined workspace names remain stable and untouched.
pub fn migrate_legacy_default_session(session: &mut Session, settings: &Settings) {
    const OLD_NAMES: [&str; 5] = ["Development", "Browsing", "Notes", "Music", "Messaging"];
    let default_entries;
    let entries: &[WorkspaceEntry] = if settings.workspaces.is_empty() {
        default_entries = default_workspaces();
        &default_entries
    } else {
        &settings.workspaces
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

    for (workspace, entry) in session.workspaces.iter_mut().zip(entries) {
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

/// Assemble workspaces, display seats, and gaps from config and optional session.
/// App routing entries always come from `settings` so old sessions never shadow config.
pub fn assemble(
    display_infos: &[DisplayInfo],
    primary_id: u32,
    settings: &Settings,
    maybe_session: Option<&Session>,
) -> Assembled {
    let use_session = maybe_session.is_some_and(|sess| !sess.workspaces.is_empty());
    let entries = resolved_entries(settings);

    let mut displays = DisplaySet::with_max_tiles(entries.clone(), settings.max_tiles);
    let mut workspaces = Vec::new();

    if use_session {
        let sess = maybe_session.unwrap();
        // Deduplicate by workspace name, restore still-live seats, then let
        // `DisplaySet::sync` heal orphans, missing seats, and stale geometry.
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
        displays.sync(&mut workspaces, display_infos, primary_id);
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

/// Spawn configured autostart commands on fresh init (one run per workspace
/// regardless of monitor hint) and return child handles for non-blocking reaping.
pub fn spawn_autostart(entries: &[WorkspaceEntry]) -> Vec<std::process::Child> {
    let mut children = Vec::new();
    for entry in entries {
        if entry.autostart.is_empty() {
            continue;
        }
        for cmd in &entry.autostart {
            log::info!("Autostart for workspace '{}': {}", entry.name, cmd);
            match crate::startup::child_command("sh")
                .arg("-c")
                .arg(cmd)
                .spawn()
            {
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
#[path = "tests/unit/bootstrap.rs"]
mod tests;
