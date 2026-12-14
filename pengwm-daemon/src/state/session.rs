use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use pengwm_core::workspace::Workspace;

mod string_key_map {
    use serde::{de, Deserialize, Deserializer, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S>(map: &BTreeMap<u32, usize>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut ser = serializer.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            ser.serialize_entry(&k.to_string(), v)?;
        }
        ser.end()
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<u32, usize>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = BTreeMap::<String, usize>::deserialize(deserializer)?;
        raw.into_iter()
            .map(|(k, v)| {
                k.parse::<u32>()
                    .map(|id| (id, v))
                    .map_err(de::Error::custom)
            })
            .collect()
    }
}

/// Versioned on-disk session snapshot (`~/.local/share/pengwm/state.toml`).
/// Stores dynamic state only; app routing entries remain config-owned.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    pub workspaces: Vec<Workspace>,
    #[serde(with = "string_key_map")]
    pub active: BTreeMap<u32, usize>,
    /// Diagnostic bundle/title snapshot projected on save (never consumed at restore, ADR-0005).
    #[serde(default)]
    pub placements: Vec<WindowPlacement>,
    #[serde(default)]
    /// Same-boot, same-process recovery evidence (ADR-0008).
    pub live_windows: Vec<LivePlacement>,
    pub gap_outer: f64,
    pub gap_inner: f64,
}

/// Diagnostic window home identified by workspace name, bundle, and title.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowPlacement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub workspace: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LivePlacement {
    pub identity: crate::adapter::LiveWindowIdentity,
    pub workspace: String,
    pub order: u64,
    pub pending: Option<pengwm_core::workspace::PendingKind>,
    pub parked: Option<super::store::ParkReason>,
}

impl Session {
    pub fn new(
        workspaces: Vec<Workspace>,
        active: BTreeMap<u32, usize>,
        placements: Vec<WindowPlacement>,
        gap_outer: f64,
        gap_inner: f64,
    ) -> Self {
        Self {
            version: 1,
            workspaces,
            active,
            placements,
            live_windows: Vec::new(),
            gap_outer,
            gap_inner,
        }
    }
}

pub fn session_file_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_STATE_HOME") {
        return PathBuf::from(dir).join("pengwm").join("state.toml");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("pengwm")
        .join("state.toml")
}

/// Return an empty workspace preserving name, monitor geometry, and preset
/// position so ephemeral `WindowId`s and focus/magnify state are not persisted.
pub fn sanitize_workspace(ws: &Workspace) -> Workspace {
    let mut sanitized = Workspace::new(
        ws.name.clone(),
        ws.monitor_id,
        ws.monitor_origin(),
        ws.monitor_size(),
    );
    sanitized.preset_index = ws.preset_index;
    sanitized
}

pub fn snapshot_from(
    workspaces: &[Workspace],
    active: &BTreeMap<u32, usize>,
    placements: Vec<WindowPlacement>,
    gap_outer: f64,
    gap_inner: f64,
) -> Session {
    let sanitized: Vec<Workspace> = workspaces.iter().map(sanitize_workspace).collect();
    Session::new(sanitized, active.clone(), placements, gap_outer, gap_inner)
}

/// Atomically write the session to `path` (tmp+rename+fsync parent).
pub fn save_to(session: &Session, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let toml_str = toml::to_string_pretty(session).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, toml_str).map_err(|e| e.to_string())?;
    // Best-effort fsync the tmp file before rename.
    if let Ok(f) = std::fs::File::open(&tmp) {
        let _ = f.sync_all();
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    // Fsync parent directory for durability (best-effort).
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// Load a session from `path`, returning `None` on missing/corrupt/version-mismatch.
pub fn load_from(path: &Path) -> Option<Session> {
    let contents = std::fs::read_to_string(path).ok()?;
    match toml::from_str::<Session>(&contents) {
        Ok(sess) if sess.version == 1 => Some(sess),
        Ok(sess) => {
            log::warn!(
                "Session file version {} unsupported (expected 1), ignoring {}",
                sess.version,
                path.display()
            );
            None
        }
        Err(e) => {
            log::warn!(
                "Failed to parse session file '{}': {}. Using defaults.",
                path.display(),
                e
            );
            None
        }
    }
}

/// Convenience loader using the default path.
pub fn load_default() -> Option<Session> {
    load_from(&session_file_path())
}

#[cfg(test)]
#[path = "tests/unit/session.rs"]
mod tests;
