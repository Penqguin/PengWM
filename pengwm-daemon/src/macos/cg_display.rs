use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::mpsc;

use pengwm_core::layout::Rect;

use crate::adapter::DisplayInfo;
use crate::event_loop::DaemonEvent;
use crate::macos::ns_workspace;

const MIN_BAND_CORRECTION: f64 = 8.0;
const MAX_BAND_CORRECTION: f64 = 200.0;
const CONSISTENT_BAND_EPSILON: i32 = 4;
const REQUIRED_BAND_OBSERVATIONS: u8 = 2;

/// Raw physical display geometry + AppKit visibleFrame top inset read from macOS.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawDisplaySnapshot {
    pub id: u32,
    pub raw_origin: (i32, i32),
    pub raw_size: (u32, u32),
    pub appkit_inset: f64,
}

impl RawDisplaySnapshot {
    fn contains_point(&self, x: f64, y: f64) -> bool {
        let ox = self.raw_origin.0 as f64;
        let oy = self.raw_origin.1 as f64;
        let w = self.raw_size.0 as f64;
        let h = self.raw_size.1 as f64;
        x >= ox && x <= ox + w && y >= oy && y <= oy + h
    }
}

#[derive(Clone, Copy)]
struct PendingBandEvidence {
    candidate: i32,
    observations: u8,
}

#[derive(Clone, Copy)]
struct PhysicalDisplayGeometry {
    raw_origin: (i32, i32),
    raw_size: (u32, u32),
    appkit_inset: f64,
}

#[derive(Clone, Copy, PartialEq)]
struct DisplayGeometryInputs {
    raw_origin: (i32, i32),
    raw_size: (u32, u32),
    appkit_inset: f64,
    learned_band: i32,
}

/// Pure per-adapter state tracker for physical display geometry changes and
/// confirmed top-band learning (Spec 0002). Owns no globals and reads no FFI;
/// callers hand it stateless [`RawDisplaySnapshot`] slices.
#[derive(Default)]
pub struct DisplayGeometryTracker {
    learned_top_bands: HashMap<u32, i32>,
    pending_evidence: HashMap<u32, PendingBandEvidence>,
    last_physical: HashMap<u32, PhysicalDisplayGeometry>,
    last_inputs: HashMap<u32, DisplayGeometryInputs>,
}

impl DisplayGeometryTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve effective [`DisplayInfo`] bounds from `snapshots`, resetting any
    /// display whose physical origin/size/inset changed and pruning stale
    /// state for disconnected displays.
    pub fn resolve(&mut self, snapshots: &[RawDisplaySnapshot]) -> Vec<DisplayInfo> {
        self.refresh_physical_geometry(snapshots);

        snapshots
            .iter()
            .map(|snap| {
                let mut origin = snap.raw_origin;
                let mut size = snap.raw_size;
                let band = self.learned_top_bands.get(&snap.id).copied().unwrap_or(0);
                let inset = snap.appkit_inset.max(band as f64);
                if inset > 0.0 {
                    origin.1 += inset as i32;
                    size.1 = size.1.saturating_sub(inset as u32);
                }

                let inputs = DisplayGeometryInputs {
                    raw_origin: snap.raw_origin,
                    raw_size: snap.raw_size,
                    appkit_inset: snap.appkit_inset,
                    learned_band: band,
                };
                if let Some(previous) = self.last_inputs.insert(snap.id, inputs) {
                    if previous != inputs {
                        log::info!(
                            "display {} geometry inputs changed: raw={:?}+{:?}, visibleFrame top inset={:.1}px, learned top band={}px; tile area={:?}+{:?}",
                            snap.id,
                            snap.raw_origin,
                            snap.raw_size,
                            snap.appkit_inset,
                            band,
                            origin,
                            size
                        );
                    }
                }

                DisplayInfo {
                    id: snap.id,
                    origin,
                    size,
                }
            })
            .collect()
    }

    /// Record WindowServer-verified top-row clamp evidence; promotes a learned
    /// top band after repeated consistent observations. Returns `true` when a
    /// learned band changed effective display geometry.
    pub fn record_top_row_clamp(
        &mut self,
        snapshots: &[RawDisplaySnapshot],
        target: Rect,
        actual: Rect,
    ) -> bool {
        let correction = actual.y - target.y;
        if !(MIN_BAND_CORRECTION..=MAX_BAND_CORRECTION).contains(&correction) {
            self.clear_pending_at(snapshots, target);
            return false;
        }
        let target_cx = target.x + target.width / 2.0;
        let target_cy = target.y + target.height / 2.0;
        let Some(snap) = snapshots
            .iter()
            .find(|s| s.contains_point(target_cx, target_cy))
        else {
            return false;
        };
        let actual_cx = actual.x + actual.width / 2.0;
        let actual_cy = actual.y + actual.height / 2.0;
        if !snap.contains_point(actual_cx, actual_cy) {
            self.pending_evidence.remove(&snap.id);
            return false;
        }

        // Measure the WindowServer-enforced floor directly from the display's
        // raw physical top (`actual.y - raw_origin.1`) rather than adding
        // `correction` on top of `learned`: stale writes emitted before the
        // workspace reseats still carry the pre-learning `target.y`, so adding
        // `correction` to `learned` double-counted the band (e.g. 25+26=51px).
        let candidate = actual.y - snap.raw_origin.1 as f64;
        if !(0.0..=MAX_BAND_CORRECTION).contains(&candidate) {
            self.pending_evidence.remove(&snap.id);
            return false;
        }

        let candidate = candidate.round() as i32;
        let entry = self
            .pending_evidence
            .entry(snap.id)
            .or_insert(PendingBandEvidence {
                candidate,
                observations: 0,
            });
        if (entry.candidate - candidate).abs() <= CONSISTENT_BAND_EPSILON {
            entry.observations = entry.observations.saturating_add(1);
            entry.candidate = (entry.candidate + candidate) / 2;
        } else {
            *entry = PendingBandEvidence {
                candidate,
                observations: 1,
            };
        }

        if entry.observations < REQUIRED_BAND_OBSERVATIONS {
            log::debug!(
                "top-band candidate for display {}: {}px total after observation {}/{}",
                snap.id,
                entry.candidate,
                entry.observations,
                REQUIRED_BAND_OBSERVATIONS
            );
            return false;
        }

        let band = self
            .pending_evidence
            .remove(&snap.id)
            .map(|e| e.candidate)
            .unwrap_or(candidate);
        let prev = self.learned_top_bands.insert(snap.id, band);
        log::info!(
            "learned top band for display {}: {}px from {} consistent top-row tile readbacks (target y {}, actual y {}, correction {:.1}px)",
            snap.id,
            band,
            REQUIRED_BAND_OBSERVATIONS,
            target.y,
            actual.y,
            correction
        );
        prev != Some(band)
    }

    pub fn has_pending_evidence(&self) -> bool {
        !self.pending_evidence.is_empty()
    }

    /// Break any incomplete pending band evidence sequence on the display
    /// containing `target` so unrelated outcomes never combine.
    pub fn clear_pending_at(&mut self, snapshots: &[RawDisplaySnapshot], target: Rect) {
        let cx = target.x + target.width / 2.0;
        let cy = target.y + target.height / 2.0;
        if let Some(snap) = snapshots.iter().find(|s| s.contains_point(cx, cy)) {
            self.pending_evidence.remove(&snap.id);
        }
    }

    fn refresh_physical_geometry(&mut self, snapshots: &[RawDisplaySnapshot]) {
        let live_ids: HashSet<u32> = snapshots.iter().map(|s| s.id).collect();
        let mut reset = Vec::new();
        for snap in snapshots {
            let current = PhysicalDisplayGeometry {
                raw_origin: snap.raw_origin,
                raw_size: snap.raw_size,
                appkit_inset: snap.appkit_inset,
            };
            if let Some(previous) = self.last_physical.get(&snap.id) {
                if previous.raw_origin != current.raw_origin
                    || previous.raw_size != current.raw_size
                    || (previous.appkit_inset - current.appkit_inset).abs() > 0.5
                {
                    reset.push(snap.id);
                }
            }
            self.last_physical.insert(snap.id, current);
        }
        self.last_physical.retain(|id, _| live_ids.contains(id));

        if !reset.is_empty() {
            for id in &reset {
                self.learned_top_bands.remove(id);
                self.pending_evidence.remove(id);
            }
            log::info!(
                "cleared learned top-band evidence after physical geometry changed on displays {:?}",
                reset
            );
        }

        let before = self.learned_top_bands.len();
        self.learned_top_bands.retain(|id, _| live_ids.contains(id));
        if self.learned_top_bands.len() != before {
            log::debug!(
                "pruned {} stale learned top band(s); keep {:?}",
                before - self.learned_top_bands.len(),
                live_ids
            );
        }
        self.pending_evidence.retain(|id, _| live_ids.contains(id));
        self.last_inputs.retain(|id, _| live_ids.contains(id));
    }
}

/// Stateless FFI snapshot of active CoreGraphics displays and AppKit top insets.
pub fn raw_display_snapshots() -> Vec<RawDisplaySnapshot> {
    let mut count: u32 = 0;
    if unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) } != 0 || count == 0 {
        return Vec::new();
    }
    let mut ids = vec![0u32; count as usize];
    let mut actual: u32 = 0;
    if unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut actual) } != 0 {
        return Vec::new();
    }
    ids.truncate(actual as usize);

    let insets = ns_workspace::screen_top_insets();
    ids.into_iter()
        .map(|id| {
            let bounds = unsafe { CGDisplayBounds(id) };
            let appkit_inset = insets
                .iter()
                .find(|(display_id, _)| *display_id == id)
                .map(|(_, inset)| *inset)
                .unwrap_or(0.0);
            RawDisplaySnapshot {
                id,
                raw_origin: (bounds.origin.x as i32, bounds.origin.y as i32),
                raw_size: (bounds.size.width as u32, bounds.size.height as u32),
                appkit_inset,
            }
        })
        .collect()
}

pub fn active_displays() -> Vec<DisplayInfo> {
    DisplayGeometryTracker::new().resolve(&raw_display_snapshots())
}

pub fn primary_display_id() -> u32 {
    unsafe { CGMainDisplayID() }
}

type CGDirectDisplayID = u32;
type CGError = i32;
type CGDisplayChangeFlags = u32;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

type CGDisplayReconfigurationCallBack = unsafe extern "C" fn(
    display: CGDirectDisplayID,
    flags: CGDisplayChangeFlags,
    refcon: *mut c_void,
);

#[allow(non_upper_case_globals)]
const kCGDisplayAddFlag: CGDisplayChangeFlags = 1 << 0;
#[allow(non_upper_case_globals)]
const kCGDisplayRemoveFlag: CGDisplayChangeFlags = 1 << 1;
#[allow(non_upper_case_globals)]
const kCGDisplaySetModeFlag: CGDisplayChangeFlags = 1 << 3;

pub fn register_hotplug_callback(event_tx: mpsc::SyncSender<DaemonEvent>) {
    let ctx = Box::into_raw(Box::new(event_tx)) as *mut c_void;

    unsafe {
        CGDisplayRegisterReconfigurationCallback(Some(hotplug_callback), ctx);
    }
}

/// Force AppKit's cached screen list to re-derive from the window server.
pub fn refresh_appkit_screen_list() {
    use objc2_foundation::{NSNotificationCenter, NSString};
    objc2::rc::autoreleasepool(|_| {
        let center = NSNotificationCenter::defaultCenter();
        unsafe {
            center.postNotificationName_object(
                &NSString::from_str("NSApplicationDidChangeScreenParametersNotification"),
                None,
            );
        }
    });
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut CGDirectDisplayID,
        display_count: *mut u32,
    ) -> CGError;
    fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
    fn CGMainDisplayID() -> CGDirectDisplayID;
    fn CGDisplayRegisterReconfigurationCallback(
        callback: Option<CGDisplayReconfigurationCallBack>,
        refcon: *mut c_void,
    );
}

unsafe extern "C" fn hotplug_callback(
    display: CGDirectDisplayID,
    flags: CGDisplayChangeFlags,
    refcon: *mut c_void,
) {
    let tx = &*(refcon as *const mpsc::SyncSender<DaemonEvent>);

    let mut reconfigured = false;
    if flags & kCGDisplayAddFlag != 0 {
        log::info!("Display added: {}", display);
        let _ = tx.try_send(DaemonEvent::MonitorAdded(display));
        reconfigured = true;
    }
    if flags & kCGDisplayRemoveFlag != 0 {
        log::info!("Display removed: {}", display);
        let _ = tx.try_send(DaemonEvent::MonitorRemoved(display));
        reconfigured = true;
    }
    if flags & kCGDisplaySetModeFlag != 0 {
        log::info!("Display resized: {}", display);
        let _ = tx.try_send(DaemonEvent::MonitorResized(display));
        reconfigured = true;
    }
    if reconfigured {
        crate::macos::spaces::invalidate_uuid_cache();
        refresh_appkit_screen_list();
        log::debug!("AppKit screen list refreshed after display reconfiguration");
        crate::ui::wake_main_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(
        id: u32,
        origin: (i32, i32),
        size: (u32, u32),
        appkit_inset: f64,
    ) -> RawDisplaySnapshot {
        RawDisplaySnapshot {
            id,
            raw_origin: origin,
            raw_size: size,
            appkit_inset,
        }
    }

    #[test]
    fn display_info_struct_size() {
        assert_eq!(std::mem::size_of::<DisplayInfo>(), 20);
    }

    #[test]
    fn display_flag_constants() {
        assert_eq!(kCGDisplayAddFlag, 1);
        assert_eq!(kCGDisplayRemoveFlag, 2);
        assert_eq!(kCGDisplaySetModeFlag, 8);
    }

    #[test]
    fn primary_display_id_function_exists() {
        fn _type_check(_f: fn() -> u32) {}
        _type_check(primary_display_id);
    }

    #[test]
    fn active_displays_function_exists() {
        fn _type_check(_f: fn() -> Vec<DisplayInfo>) {}
        _type_check(active_displays);
    }

    #[test]
    fn consistent_top_row_clamps_teach_learned_band_in_resolve() {
        let mut tracker = DisplayGeometryTracker::new();
        let snaps = [snap(1, (0, 0), (1920, 1080), 25.0)];
        assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 25));

        let target = Rect::new(10.0, 25.0, 800.0, 600.0);
        let renormalized = Rect::new(10.0, 55.0, 800.0, 600.0);

        // One observation stays pending; second consistent observation promotes 25 + 30 = 55px.
        tracker.record_top_row_clamp(&snaps, target, renormalized);
        assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 25));

        tracker.record_top_row_clamp(&snaps, target, renormalized);
        let resolved = tracker.resolve(&snaps);
        assert_eq!(resolved[0].origin, (0, 55));
        assert_eq!(resolved[0].size, (1920, 1025));
    }

    #[test]
    fn inconsistent_observations_reset_pending_count() {
        let mut tracker = DisplayGeometryTracker::new();
        let snaps = [snap(1, (0, 0), (1920, 1080), 0.0)];
        let target = Rect::new(10.0, 0.0, 800.0, 600.0);

        tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 25.0, 800.0, 600.0));
        tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 45.0, 800.0, 600.0));
        assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 0));

        // Second matching 45px observation completes the sequence.
        tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 45.0, 800.0, 600.0));
        assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 45));
    }

    #[test]
    fn hide_clamps_and_width_only_pins_clear_pending_and_teach_nothing() {
        let mut tracker = DisplayGeometryTracker::new();
        let snaps = [snap(1, (0, 0), (1920, 1080), 25.0)];
        let target = Rect::new(10.0, 25.0, 800.0, 600.0);

        // Prime 1 pending observation, then interrupt with a 500px hide clamp.
        tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 55.0, 800.0, 600.0));
        tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 525.0, 800.0, 600.0));
        tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 55.0, 800.0, 600.0));
        assert_eq!(
            tracker.resolve(&snaps)[0].origin,
            (0, 25),
            "500px hide clamp must break pending sequence"
        );

        // Width-only pin leaves y untouched: teaches nothing and resets pending.
        tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 25.0, 820.0, 600.0));
        tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 55.0, 800.0, 600.0));
        assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 25));
    }

    #[test]
    fn multi_display_learns_per_display_and_rejects_cross_display_clamps() {
        let mut tracker = DisplayGeometryTracker::new();
        let snaps = [
            snap(1, (0, 0), (1920, 1080), 25.0),
            snap(2, (1920, 100), (1200, 800), 0.0),
        ];

        // Target on display 2, actual center landed on display 1 -> ignored.
        let t2 = Rect::new(2000.0, 100.0, 800.0, 600.0);
        tracker.record_top_row_clamp(&snaps, t2, Rect::new(100.0, 130.0, 800.0, 600.0));
        tracker.record_top_row_clamp(&snaps, t2, Rect::new(2000.0, 130.0, 800.0, 600.0));
        assert_eq!(tracker.resolve(&snaps)[1].origin, (1920, 100));

        // Second consistent observation on display 2 learns only on display 2.
        tracker.record_top_row_clamp(&snaps, t2, Rect::new(2000.0, 130.0, 800.0, 600.0));
        let resolved = tracker.resolve(&snaps);
        assert_eq!(resolved[0].origin, (0, 25));
        assert_eq!(resolved[1].origin, (1920, 130));
    }

    #[test]
    fn physical_geometry_change_and_disconnect_prune_only_affected_display() {
        let mut tracker = DisplayGeometryTracker::new();
        let initial = [
            snap(1, (0, 0), (1920, 1080), 25.0),
            snap(2, (1920, 0), (1200, 800), 0.0),
        ];
        let t1 = Rect::new(10.0, 25.0, 800.0, 600.0);
        let t2 = Rect::new(1930.0, 0.0, 800.0, 600.0);
        for _ in 0..2 {
            tracker.record_top_row_clamp(&initial, t1, Rect::new(10.0, 55.0, 800.0, 600.0));
            tracker.record_top_row_clamp(&initial, t2, Rect::new(1930.0, 30.0, 800.0, 600.0));
        }
        let before = tracker.resolve(&initial);
        assert_eq!(before[0].origin, (0, 55));
        assert_eq!(before[1].origin, (1920, 30));

        // Display 2 changes size: clears display 2 band, keeps display 1 band.
        let resized = [
            snap(1, (0, 0), (1920, 1080), 25.0),
            snap(2, (1920, 0), (1600, 900), 0.0),
        ];
        let after_resize = tracker.resolve(&resized);
        assert_eq!(after_resize[0].origin, (0, 55));
        assert_eq!(after_resize[1].origin, (1920, 0));

        // Disconnect display 1, then replug: its learned band was pruned.
        tracker.resolve(&[snap(2, (1920, 0), (1600, 900), 0.0)]);
        let replugged = tracker.resolve(&resized);
        assert_eq!(replugged[0].origin, (0, 25));
    }

    #[test]
    fn repeated_stale_targets_after_learning_do_not_double_count_band() {
        let mut tracker = DisplayGeometryTracker::new();
        // Secondary display with 0px AppKit visibleFrame inset but a 30px
        // WindowServer menu bar and 5px outer gap (target.y = 5, actual.y = 30).
        let snaps = [snap(5, (-1135, 0), (1135, 789), 0.0)];
        let stale_target = Rect::new(-1130.0, 5.0, 1125.0, 779.0);
        let clamped_actual = Rect::new(-1130.0, 30.0, 1125.0, 754.0);

        // First two observations learn the exact 30px menu-bar band.
        assert!(!tracker.record_top_row_clamp(&snaps, stale_target, clamped_actual));
        assert!(tracker.record_top_row_clamp(&snaps, stale_target, clamped_actual));
        let first = tracker.resolve(&snaps);
        assert_eq!(first[0].origin, (-1135, 30));
        assert_eq!(first[0].size, (1135, 759));

        // Additional writes sent with the pre-reseat target before `heal_topology`
        // runs must remain idempotent at 30px, never compounding to 55-60px.
        assert!(!tracker.record_top_row_clamp(&snaps, stale_target, clamped_actual));
        assert!(!tracker.record_top_row_clamp(&snaps, stale_target, clamped_actual));
        let second = tracker.resolve(&snaps);
        assert_eq!(second[0].origin, (-1135, 30));
        assert_eq!(second[0].size, (1135, 759));
    }
}
