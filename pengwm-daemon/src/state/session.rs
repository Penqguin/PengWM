use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use pengwm_core::workspace::Workspace;

mod string_key_map {
    use serde::{de, Deserializer, Serializer};
    use std::collections::BTreeMap;

    fn format_u32(mut n: u32, buf: &mut [u8; 10]) -> &str {
        let mut i = buf.len();
        loop {
            i -= 1;
            buf[i] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        std::str::from_utf8(&buf[i..]).expect("ASCII digits are valid UTF-8")
    }

    pub fn serialize<S>(map: &BTreeMap<u32, usize>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut ser = serializer.serialize_map(Some(map.len()))?;
        let mut buf = [0u8; 10];
        for (&k, &v) in map {
            ser.serialize_entry(format_u32(k, &mut buf), &v)?;
        }
        ser.end()
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<u32, usize>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct U32Key(u32);

        impl<'de> de::Deserialize<'de> for U32Key {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct KeyVisitor;

                impl de::Visitor<'_> for KeyVisitor {
                    type Value = U32Key;

                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("a u32 integer encoded as a string key")
                    }

                    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                        v.parse::<u32>().map(U32Key).map_err(E::custom)
                    }
                }

                deserializer.deserialize_str(KeyVisitor)
            }
        }

        struct MapVisitor;

        impl<'de> de::Visitor<'de> for MapVisitor {
            type Value = BTreeMap<u32, usize>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map with stringified u32 keys")
            }

            fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
            where
                M: de::MapAccess<'de>,
            {
                let mut map = BTreeMap::new();
                while let Some((U32Key(k), v)) = access.next_entry()? {
                    map.insert(k, v);
                }
                Ok(map)
            }
        }

        deserializer.deserialize_map(MapVisitor)
    }
}

/// Versioned on-disk session snapshot. Stored at
/// `~/.local/share/pengwm/state.toml` (or `$XDG_STATE_HOME/pengwm/state.toml`).
///
/// Deliberately carries no routing `entries`: routing is a config-owned
/// birth decision (`Settings.workspaces`), and a snapshot that carried it
/// became a second source of truth — a session saved by an older binary
/// shadowed every later default/config change and re-saved itself on each
/// quit (the stale-entries fork). The session owns dynamic state only:
/// workspace topology, active seats, gaps, and the window placement
/// records (below) the seatbelt projects each save.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    pub workspaces: Vec<Workspace>,
    #[serde(with = "string_key_map")]
    pub active: BTreeMap<u32, usize>,
    /// Where each window lived at save time, identified by durable
    /// identity (bundle + title), not by the ephemeral `WindowId`. Empty
    /// on a fresh init; old files load with an empty default. Diagnostic
    /// data since ADR-0005: projected every save, never consumed at
    /// restore — a new window routes by config, then the active
    /// workspace.
    #[serde(default)]
    pub placements: Vec<WindowPlacement>,
    #[serde(default)]
    /// Same-boot, same-process recovery evidence, distinct from diagnostic
    /// app/title placements. Unverifiable records follow fresh routing.
    pub live_windows: Vec<LivePlacement>,
    pub gap_outer: f64,
    pub gap_inner: f64,
}

/// One window's remembered home: the workspace **name** (names are stable
/// across restore; indices are not) plus the identity evidence captured
/// at note time. `WindowId` is deliberately absent — it dies with the
/// daemon process. Bundle and title survive it, across a WM restart *and*
/// a reboot; the pid is deliberately absent too — it is app-level
/// identity, so an app's next window could wrongly inherit it.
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

/// Sanitize a workspace for persistence: keep name/monitor/geometry/preset
/// and split topology, but strip all window leaves so stale WindowIds don't
/// survive a reboot. We keep Split nodes with their ratios so the layout
/// skeleton survives; window children are pruned.
///
/// For now we do a simpler sanitize: return an empty workspace with the same
/// metadata. The split skeleton is lost, but the workspace is clean and
/// routing will recreate splits. This satisfies "topology only + re-route"
/// without complex arena surgery. A future enhancement can keep Split nodes.
pub fn sanitize_workspace(ws: &Workspace) -> Workspace {
    let mut sanitized = Workspace::new(
        ws.name.clone(),
        ws.monitor_id,
        ws.monitor_origin(),
        ws.monitor_size(),
    );
    // Preserve preset position; magnify never persists. Focus/tree reset.
    sanitized.preset_index = ws.preset_index;
    sanitized
}

/// Build a Session snapshot from the live `StateManager` fields, sanitizing
/// workspaces so no WindowIds are persisted (they die with the process;
/// `placements` carries the durable identity instead). Routing entries are
/// config-owned and never ride the snapshot (see the `Session` docs).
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
mod tests {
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
        assert_eq!(loaded_toml.workspaces[0].all_windows(), vec![101]);
        assert_eq!(loaded_toml.workspaces[0].focused_window_id(), Some(101));

        // Also verify legacy JSON payload containing `"is_focused": true`.
        let json_str = serde_json::to_string(&sess).unwrap();
        let legacy_json =
            json_str.replace("\"window_id\":101", "\"window_id\":101,\"is_focused\":true");
        assert_ne!(legacy_json, json_str);
        let loaded_json: Session = serde_json::from_str(&legacy_json)
            .expect("legacy JSON session with is_focused must load");
        assert_eq!(loaded_json.workspaces[0].all_windows(), vec![101]);
        assert_eq!(loaded_json.workspaces[0].focused_window_id(), Some(101));
    }
}
