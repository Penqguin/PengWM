//! Session persistence, placement seatbelt, and same-boot live recovery.
//!
//! Combines:
//! - **Placement seatbelt**: `window -> (pid, workspace idx, bundle, title, pending, order)`
//!   captured at every placement change so a misjudged untrack returns to its
//!   current-session home rather than falling back to config or active workspace.
//!   Confirmed OS destroy tombstones block same-id rediscovery; indirect untracks
//!   retain rediscovery trust; all records die with their pid.
//! - **Session snapshot drain**: projects diagnostic `WindowPlacement` (ADR-0005)
//!   and `LivePlacement` (ADR-0008) records atomically at shutdown or once per
//!   [`SESSION_SAVE_INTERVAL`] when dirty.
//! - **Live recovery**: verifies same-boot, same-process, WindowId/PID, and unique
//!   readable `AXIdentifier` records on daemon restart, without consulting diagnostic
//!   bundle/title `placements`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pengwm_core::tree::WindowId;
use pengwm_core::workspace::{PendingWindow, Workspace};

use super::session::{self, LivePlacement, Session, WindowPlacement};
use super::store::{RoutingVerdict, WindowStore};
use super::{AppIdentity, StateManager};

/// How many stale rediscovery records one pid may hold in addition to its live
/// windows. Churn stays bounded while live homes and queues survive.
const SEATBELT_CAP_PER_PID: usize = 8;

/// How long a dirty session waits before the tick drains it to disk.
/// Short enough that a crash loses seconds of placement, long enough that a
/// burst of changes costs one write rather than one per change.
pub(super) const SESSION_SAVE_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RediscoveryHint {
    pub(super) workspace_idx: usize,
    pub(super) pending: Option<PendingWindow>,
    pub(super) order: u64,
}

pub(super) struct PlacementInput {
    pub(super) pid: i32,
    pub(super) idx: usize,
    pub(super) bundle: Option<String>,
    pub(super) title: Option<String>,
    pub(super) pending: Option<PendingWindow>,
    pub(super) order: u64,
}

#[derive(Debug, Clone)]
struct PlacementRecord {
    pid: i32,
    idx: usize,
    bundle: Option<String>,
    title: Option<String>,
    pending: Option<PendingWindow>,
    order: u64,
    /// When the record was last confirmed as the window's current placement.
    /// Used by the per-pid stale tombstone cap so newest K survive.
    noted_at: Instant,
    /// `true` only when an authoritative destroy (AX destroyed notification or
    /// recycled WindowId owned by another pid) was observed.
    confirmed_destroyed: bool,
}

/// Owns the placement seatbelt and throttled atomic session persistence.
pub(super) struct SessionPersistence {
    seatbelt: BTreeMap<WindowId, PlacementRecord>,
    dirty: bool,
    last_save: Instant,
    path: PathBuf,
}

impl SessionPersistence {
    pub(super) fn new(path: PathBuf, now: Instant) -> Self {
        Self {
            seatbelt: BTreeMap::new(),
            dirty: false,
            last_save: now,
            path,
        }
    }

    #[cfg(test)]
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub(super) fn rediscovery_hint(
        &self,
        window_id: WindowId,
        pid: i32,
        workspace_count: usize,
        is_tracked: bool,
    ) -> Option<RediscoveryHint> {
        let rec = self.seatbelt.get(&window_id)?;
        if rec.pid != pid || rec.idx >= workspace_count {
            return None;
        }
        if is_tracked || !rec.confirmed_destroyed {
            log::info!(
                "Placement seatbelt: rediscovered window {} pid {} returns to workspace {}",
                window_id,
                pid,
                rec.idx
            );
            return Some(RediscoveryHint {
                workspace_idx: rec.idx,
                pending: rec.pending,
                order: rec.order,
            });
        }
        log::debug!(
            "Placement seatbelt: window {} tombstone is a confirmed destroy — a same-id birth routes fresh",
            window_id
        );
        None
    }

    pub(super) fn note_placement(
        &mut self,
        window_id: WindowId,
        input: PlacementInput,
        now: Instant,
        is_tracked: impl Fn(WindowId) -> bool,
    ) {
        let pid = input.pid;
        if let Some(rec) = self.seatbelt.get_mut(&window_id) {
            if rec.pid == input.pid
                && rec.idx == input.idx
                && rec.bundle == input.bundle
                && rec.title == input.title
                && rec.pending == input.pending
                && rec.order == input.order
            {
                rec.noted_at = now;
                // Demonstrably alive and placed again: retire any prior
                // unconfirmed-untrack judgment.
                rec.confirmed_destroyed = false;
                self.dirty = true;
                return;
            }
        }
        self.seatbelt.insert(
            window_id,
            PlacementRecord {
                pid: input.pid,
                idx: input.idx,
                bundle: input.bundle,
                title: input.title,
                pending: input.pending,
                order: input.order,
                noted_at: now,
                confirmed_destroyed: false,
            },
        );
        Self::prune_stale_in(&mut self.seatbelt, pid, &is_tracked);
        self.dirty = true;
    }

    pub(super) fn note_closed(
        &mut self,
        window_id: WindowId,
        pid: i32,
        confirmed: bool,
        is_tracked: impl Fn(WindowId) -> bool,
    ) {
        if let Some(rec) = self.seatbelt.get_mut(&window_id) {
            rec.confirmed_destroyed |= confirmed;
        }
        Self::prune_stale_in(&mut self.seatbelt, pid, &is_tracked);
        self.dirty = true;
    }

    pub(super) fn forget(&mut self, window_id: WindowId) {
        self.seatbelt.remove(&window_id);
        self.dirty = true;
    }

    pub(super) fn expire_pid(&mut self, pid: i32) {
        self.seatbelt.retain(|_, rec| rec.pid != pid);
    }

    fn prune_stale_in(
        seatbelt: &mut BTreeMap<WindowId, PlacementRecord>,
        pid: i32,
        is_tracked: &impl Fn(WindowId) -> bool,
    ) {
        let mut stale: Vec<_> = seatbelt
            .iter()
            .filter(|(wid, rec)| rec.pid == pid && !is_tracked(**wid))
            .map(|(&wid, rec)| (wid, rec.noted_at))
            .collect();
        stale.sort_by_key(|(_, at)| *at);
        let excess = stale.len().saturating_sub(SEATBELT_CAP_PER_PID);
        for (wid, _) in stale.into_iter().take(excess) {
            seatbelt.remove(&wid);
        }
    }

    /// Durable diagnostic projection (ADR-0005): reads no OS state so saves
    /// remain safe mid-blackout.
    pub(super) fn capture_placements(&self, workspaces: &[Workspace]) -> Vec<WindowPlacement> {
        self.seatbelt
            .iter()
            .filter(|(_, rec)| rec.bundle.is_some() || rec.title.is_some())
            .map(|(wid, rec)| (wid, rec, workspaces.get(rec.idx)))
            .filter_map(|(wid, rec, ws)| {
                let ws = ws?;
                log::debug!(
                    "capture_placements: window {} -> {} (bundle {:?}, title {:?})",
                    wid,
                    ws.name,
                    rec.bundle,
                    rec.title
                );
                Some(WindowPlacement {
                    bundle: rec.bundle.clone(),
                    title: rec.title.clone(),
                    workspace: ws.name.clone(),
                })
            })
            .collect()
    }

    pub(super) fn should_drain(&self, now: Instant) -> bool {
        self.dirty && now.saturating_duration_since(self.last_save) >= SESSION_SAVE_INTERVAL
    }

    pub(super) fn save_to(
        &mut self,
        sess: &Session,
        path: &Path,
        now: Instant,
    ) -> Result<(), String> {
        let res = session::save_to(sess, path);
        if res.is_ok() {
            self.dirty = false;
            self.last_save = now;
        }
        res
    }

    pub(super) fn save_if_dirty(&mut self, now: Instant, build: impl FnOnce(&Self) -> Session) {
        if !self.should_drain(now) {
            return;
        }
        let sess = build(self);
        let path = self.path.clone();
        if let Err(e) = self.save_to(&sess, &path, now) {
            log::warn!("Periodic session save failed: {}", e);
            // Defer the retry a full interval so a wedged disk cannot fsync every tick.
            self.last_save = now;
        }
    }
}

fn capture_live_windows_from(store: &WindowStore, workspaces: &[Workspace]) -> Vec<LivePlacement> {
    let mut records = Vec::new();
    for &id in store.all_window_pids().keys() {
        if store.routing_verdict(id) != Some(RoutingVerdict::Tiled) {
            continue;
        }
        let Some(identity) = store.identity(id) else {
            continue;
        };
        let parked = store.parked_entry(id);
        let Some(idx) = pengwm_core::workspace::position_of_member(workspaces, id)
            .or_else(|| parked.map(|p| p.idx))
        else {
            continue;
        };
        let Some(ws) = workspaces.get(idx) else {
            continue;
        };
        let pending = ws
            .pending_window(id)
            .or_else(|| parked.and_then(|p| p.pending));
        records.push(LivePlacement {
            identity: identity.clone(),
            workspace: ws.name.clone(),
            order: store.opening_order(id).unwrap_or(0),
            pending: pending.map(|p| p.kind),
            parked: parked.map(|p| p.reason),
        });
    }
    records.sort_by_key(|p| p.order);
    records
}

fn build_session_snapshot(
    workspaces: &[Workspace],
    active: &BTreeMap<u32, usize>,
    persistence: &SessionPersistence,
    store: &WindowStore,
    gap_outer: f64,
    gap_inner: f64,
) -> Session {
    let mut sess = session::snapshot_from(
        workspaces,
        active,
        persistence.capture_placements(workspaces),
        gap_outer,
        gap_inner,
    );
    sess.live_windows = capture_live_windows_from(store, workspaces);
    sess
}

impl StateManager {
    pub(super) fn rediscovery_hint(
        &self,
        window_id: WindowId,
        pid: i32,
    ) -> Option<RediscoveryHint> {
        self.persistence.rediscovery_hint(
            window_id,
            pid,
            self.workspaces.len(),
            self.store.contains(window_id),
        )
    }

    pub(super) fn note_where(&mut self, window_id: WindowId) {
        self.note_where_with_identity(window_id, None);
    }

    pub(super) fn note_where_with_identity(
        &mut self,
        window_id: WindowId,
        known: Option<(i32, &AppIdentity)>,
    ) {
        if self.is_popup_anywhere(window_id) {
            return;
        }
        let Some(pid) = self.store.pid_for(window_id) else {
            return;
        };
        let Some(idx) = self.find_workspace_of_any(window_id) else {
            return;
        };
        let bundle = match known {
            Some((known_pid, identity)) if known_pid == pid => {
                identity.bundle.as_deref().map(str::to_owned)
            }
            _ => self.app_identity(pid).bundle.as_deref().map(str::to_owned),
        };
        let title = self.os.window_title(window_id);
        let pending = self.workspaces[idx].pending_window(window_id);
        let order = self.store.order(window_id);
        let store = &self.store;
        self.persistence.note_placement(
            window_id,
            PlacementInput {
                pid,
                idx,
                bundle,
                title,
                pending,
                order,
            },
            Instant::now(),
            |wid| store.contains(wid),
        );
    }

    pub(super) fn note_placement_closed(&mut self, window_id: WindowId, pid: i32, confirmed: bool) {
        let store = &self.store;
        self.persistence
            .note_closed(window_id, pid, confirmed, |wid| store.contains(wid));
    }

    pub(super) fn forget_placement(&mut self, window_id: WindowId) {
        self.persistence.forget(window_id);
    }

    pub(super) fn expire_pid(&mut self, pid: i32) {
        self.persistence.expire_pid(pid);
    }

    #[cfg(test)]
    pub(super) fn capture_placements(&self) -> Vec<WindowPlacement> {
        self.persistence.capture_placements(&self.workspaces)
    }

    #[cfg(test)]
    pub(super) fn capture_live_windows(&self) -> Vec<LivePlacement> {
        capture_live_windows_from(&self.store, &self.workspaces)
    }

    pub(super) fn restore_live_windows(&mut self, records: &[LivePlacement]) {
        let mut records: Vec<_> = records.iter().collect();
        // Rebuild existing tiles before offering their slots to waiting windows.
        records.sort_by_key(|p| (p.pending.is_some() || p.parked.is_some(), p.order));
        for record in &records {
            let id = record.identity.window_id;
            if self.find_workspace_of_any(id).is_some() || self.store.is_parked(id) {
                continue;
            }
            if self.store.pid_for(id) != Some(record.identity.pid) {
                continue;
            }
            let Some(idx) = self
                .workspaces
                .iter()
                .position(|ws| ws.name == record.workspace)
            else {
                continue;
            };
            let duplicates = records
                .iter()
                .filter(|other| {
                    other.identity.pid == record.identity.pid
                        && other.identity.accessibility_id == record.identity.accessibility_id
                })
                .count();
            if duplicates != 1 || self.os.window_identity(id).as_ref() != Some(&record.identity) {
                continue;
            }
            let class = self
                .os
                .window_class_fresh(id)
                .or_else(|| self.os.window_kind(id));
            let app = self.app_identity(record.identity.pid);
            if !self.window_is_tileable(class, &app) {
                continue;
            }
            self.store.note_routed(id, RoutingVerdict::Tiled);
            self.store.note_identity(id, Some(record.identity.clone()));
            self.store.restore_order(id, record.order);
            self.restore_verified_member(record, idx);
        }
        for idx in 0..self.workspaces.len() {
            self.fill_workspace_slots(idx);
            if self.displays.is_visible(idx, &self.workspaces) {
                self.apply_layout(idx);
            }
        }
        self.persistence.mark_dirty();
    }

    pub fn save_session(&mut self, path: &Path) -> Result<(), String> {
        self.save_session_at(path, Instant::now())
    }

    pub(super) fn save_session_at(&mut self, path: &Path, now: Instant) -> Result<(), String> {
        let sess = build_session_snapshot(
            &self.workspaces,
            self.displays.active(),
            &self.persistence,
            &self.store,
            self.gap_outer,
            self.gap_inner,
        );
        self.persistence.save_to(&sess, path, now)
    }

    pub(super) fn save_default_session(&mut self) -> Result<(), String> {
        let path = self.persistence.path.clone();
        self.save_session_at(&path, Instant::now())
    }

    pub(super) fn save_session_if_dirty(&mut self, now: Instant) {
        let workspaces = &self.workspaces;
        let displays = &self.displays;
        let store = &self.store;
        let gap_outer = self.gap_outer;
        let gap_inner = self.gap_inner;
        self.persistence.save_if_dirty(now, |p| {
            build_session_snapshot(
                workspaces,
                displays.active(),
                p,
                store,
                gap_outer,
                gap_inner,
            )
        });
    }

    #[cfg(test)]
    pub(super) fn session_path(&self) -> &Path {
        self.persistence.path()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pengwm-persistence-unit-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn empty_session() -> Session {
        Session::new(
            vec![Workspace::new("ws-1".into(), 1, (0, 0), (1920, 1080))],
            BTreeMap::from([(1, 0)]),
            vec![],
            10.0,
            5.0,
        )
    }

    fn placement(pid: i32, idx: usize, order: u64) -> PlacementInput {
        PlacementInput {
            pid,
            idx,
            bundle: Some("com.test".into()),
            title: Some(format!("win-{order}")),
            pending: None,
            order,
        }
    }

    #[test]
    fn throttle_drains_after_interval_and_rearms_on_mutation() {
        let dir = tmp_dir("throttle");
        let path = dir.join("state.toml");
        let t0 = Instant::now();
        let mut p = SessionPersistence::new(path.clone(), t0);

        assert!(!p.should_drain(t0 + SESSION_SAVE_INTERVAL + Duration::from_secs(1)));

        p.note_placement(100, placement(42, 0, 1), t0, |_| true);
        assert!(!p.should_drain(t0 + SESSION_SAVE_INTERVAL - Duration::from_millis(1)));

        let t1 = t0 + SESSION_SAVE_INTERVAL;
        p.save_if_dirty(t1, |_| empty_session());
        assert!(path.exists(), "dirty session writes at interval");
        assert!(!p.should_drain(t1 + SESSION_SAVE_INTERVAL));

        p.note_placement(100, placement(42, 1, 1), t1, |_| true);
        assert!(!p.should_drain(t1 + SESSION_SAVE_INTERVAL - Duration::from_millis(1)));
        assert!(p.should_drain(t1 + SESSION_SAVE_INTERVAL));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_save_defers_retry_for_full_interval() {
        let dir = tmp_dir("retry-defer");
        // Pointing at an existing directory causes save_to rename/write to fail cleanly.
        let t0 = Instant::now();
        let mut p = SessionPersistence::new(dir.clone(), t0);
        p.mark_dirty();

        let t1 = t0 + SESSION_SAVE_INTERVAL;
        p.save_if_dirty(t1, |_| empty_session());
        assert!(
            !p.should_drain(t1 + Duration::from_secs(1)),
            "failed save must back off for a full interval"
        );
        assert!(p.should_drain(t1 + SESSION_SAVE_INTERVAL));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tombstone_cap_evicts_oldest_while_retaining_live_windows() {
        let mut t = Instant::now();
        let mut p = SessionPersistence::new(PathBuf::from("/tmp/unused"), t);

        // Windows 1..=3 stay tracked/live; windows 100..112 become tombstones.
        for live in 1..=3u64 {
            t += Duration::from_millis(1);
            p.note_placement(live, placement(42, 0, live), t, |_| true);
        }
        for wid in 100..112u64 {
            t += Duration::from_millis(1);
            p.note_placement(wid, placement(42, 1, wid), t, |id| id <= 3 || id == wid);
            p.note_closed(wid, 42, false, |id| id <= 3);
        }

        // All 3 live windows survive.
        for live in 1..=3u64 {
            assert!(p.rediscovery_hint(live, 42, 4, true).is_some());
        }
        // Only the newest SEATBELT_CAP_PER_PID (8) tombstones (104..112) survive.
        assert!(p.rediscovery_hint(103, 42, 4, false).is_none());
        assert!(p.rediscovery_hint(104, 42, 4, false).is_some());
        assert!(p.rediscovery_hint(111, 42, 4, false).is_some());
    }

    #[test]
    fn confirmed_destroy_blocks_rediscovery_while_unconfirmed_admits_it() {
        let t0 = Instant::now();
        let mut p = SessionPersistence::new(PathBuf::from("/tmp/unused"), t0);
        p.note_placement(100, placement(42, 2, 7), t0, |_| true);
        p.note_placement(200, placement(42, 3, 8), t0, |_| true);

        p.note_closed(100, 42, false, |wid| wid != 100);
        assert_eq!(
            p.rediscovery_hint(100, 42, 4, false),
            Some(RediscoveryHint {
                workspace_idx: 2,
                pending: None,
                order: 7,
            })
        );

        p.note_closed(200, 42, true, |_| false);
        assert_eq!(p.rediscovery_hint(200, 42, 4, false), None);
    }

    #[test]
    fn expire_pid_removes_only_matching_pid_records() {
        let t0 = Instant::now();
        let mut p = SessionPersistence::new(PathBuf::from("/tmp/unused"), t0);
        p.note_placement(100, placement(42, 1, 1), t0, |_| true);
        p.note_placement(200, placement(99, 2, 2), t0, |_| true);

        p.expire_pid(42);
        assert!(p.rediscovery_hint(100, 42, 4, false).is_none());
        assert!(p.rediscovery_hint(200, 99, 4, true).is_some());
    }

    #[test]
    fn forget_removes_record_and_marks_dirty() {
        let dir = tmp_dir("forget");
        let path = dir.join("state.toml");
        let t0 = Instant::now();
        let mut p = SessionPersistence::new(path.clone(), t0);
        p.note_placement(100, placement(42, 1, 1), t0, |_| true);
        p.save_to(&empty_session(), &path, t0).unwrap();

        p.forget(100);
        assert!(p.rediscovery_hint(100, 42, 4, false).is_none());
        assert!(p.should_drain(t0 + SESSION_SAVE_INTERVAL));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
