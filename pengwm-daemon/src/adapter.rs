use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use pengwm_core::layout::{HidePlacement, Rect, WriteOutcome};
use pengwm_core::tree::WindowId;

/// Evidence scoped to one OS boot, process lifetime, and accessibility window.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LiveWindowIdentity {
    pub boot: String,
    pub process_start: (u64, u64),
    pub pid: i32,
    pub window_id: WindowId,
    pub accessibility_id: String,
}

/// Typed per-window classification returned across `OsAdapter::window_kind`.
/// `Standard` tiles; `Dialog` / `SystemDialog` / `Floating` become workspace-bound
/// popups; `Untracked` floats across workspaces; `Sheet` and `Unknown` are ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowClass {
    /// `AXStandardWindow` — tiled.
    Standard,
    /// App dialogs and modal panels (`AXDialog`).
    Dialog,
    /// System dialogs (`AXSystemDialog`).
    SystemDialog,
    /// Floating windows: PiP, launcher panels, Chromium popups (`AXFloatingWindow`).
    Floating,
    /// Cross-workspace untracked overlay (ADR-0002): never tiled, parked, or hidden
    /// with its workspace. Set by the CG window-level gate or `float_apps`.
    Untracked,
    /// Sheets attached to a parent window — ignored.
    Sheet,
    /// Anything else, including unreadable or missing attributes.
    Unknown,
}

impl WindowClass {
    /// True for workspace-bound popup classes (restricted apps also route
    /// `Standard` windows as popups during routing).
    pub fn is_popup(self) -> bool {
        matches!(
            self,
            WindowClass::Dialog | WindowClass::SystemDialog | WindowClass::Floating
        )
    }

    /// True when discovery should cache, observe, and emit events for the window.
    pub fn is_manageable(self) -> bool {
        !matches!(self, WindowClass::Sheet | WindowClass::Unknown)
    }

    /// Pure role/subrole → `WindowClass` mapping.
    pub fn classify_window(role: Option<&str>, subrole: Option<&str>) -> WindowClass {
        if role != Some(AX_WINDOW_ROLE) {
            return WindowClass::Unknown;
        }
        match subrole {
            Some(AX_STANDARD_WINDOW_SUBROLE) => WindowClass::Standard,
            Some(AX_DIALOG_SUBROLE) => WindowClass::Dialog,
            Some(AX_SYSTEM_DIALOG_SUBROLE) => WindowClass::SystemDialog,
            Some(AX_FLOATING_WINDOW_SUBROLE) => WindowClass::Floating,
            Some(AX_SHEET_SUBROLE) => WindowClass::Sheet,
            _ => WindowClass::Unknown,
        }
    }

    /// CG window-level gate (ADR-0002): any manageable window above normal level (0)
    /// is treated as `Untracked`; `None` (unreadable CG snapshot) keeps `class`.
    pub fn apply_level_gate(class: WindowClass, level: Option<i32>) -> WindowClass {
        if class.is_manageable() && level.is_some_and(|l| l != 0) {
            return WindowClass::Untracked;
        }
        class
    }
}

/// AX role/subrole strings mirroring `accessibility_sys`'s `CFStringRef` statics
/// so classification stays pure and unit-testable.
pub(crate) const AX_WINDOW_ROLE: &str = "AXWindow";
const AX_STANDARD_WINDOW_SUBROLE: &str = "AXStandardWindow";
const AX_DIALOG_SUBROLE: &str = "AXDialog";
const AX_SYSTEM_DIALOG_SUBROLE: &str = "AXSystemDialog";
const AX_FLOATING_WINDOW_SUBROLE: &str = "AXFloatingWindow";
const AX_SHEET_SUBROLE: &str = "AXSheet";

/// The NSWorkspace identity reads for one pid: bundle id and display name.
/// Stored as `Arc<str>` so memo reads clone only atomic refcounts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppIdentity {
    pub bundle: Option<Arc<str>>,
    pub name: Option<Arc<str>>,
}

/// Inline-backed per-display native-Space gate statuses (zero heap
/// allocations for up to 8 displays).
#[derive(Debug, Clone)]
pub struct SpaceDesktopStates {
    inline: [(u32, bool); 8],
    len: usize,
    overflow: Vec<(u32, bool)>,
}

impl Default for SpaceDesktopStates {
    fn default() -> Self {
        Self::new()
    }
}

impl SpaceDesktopStates {
    pub fn new() -> Self {
        Self {
            inline: [(0, true); 8],
            len: 0,
            overflow: Vec::new(),
        }
    }

    pub fn push(&mut self, display_id: u32, on_first_desktop: bool) {
        if self.len < self.inline.len() {
            self.inline[self.len] = (display_id, on_first_desktop);
            self.len += 1;
        } else {
            self.overflow.push((display_id, on_first_desktop));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, bool)> + '_ {
        self.inline[..self.len]
            .iter()
            .copied()
            .chain(self.overflow.iter().copied())
    }

    pub fn get(&self, display_id: u32) -> Option<bool> {
        self.iter()
            .find_map(|(id, on_first)| (id == display_id).then_some(on_first))
    }

    pub fn all_on_first_desktop(&self) -> bool {
        self.iter().all(|(_, on_first)| on_first)
    }
}

impl FromIterator<(u32, bool)> for SpaceDesktopStates {
    fn from_iter<T: IntoIterator<Item = (u32, bool)>>(iter: T) -> Self {
        let mut out = Self::new();
        for (id, on_first) in iter {
            out.push(id, on_first);
        }
        out
    }
}

/// Coarse OS hit-test target for a passive left mouse-down click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickTarget {
    Window {
        window_id: WindowId,
        display_id: u32,
    },
    Desktop {
        display_id: u32,
    },
    SystemUi,
}

pub trait ObserverRegistry {
    fn attach_observer(&mut self, pid: i32);
    fn ensure_observer(&mut self, pid: i32) {
        self.attach_observer(pid);
    }
    fn detach_observer(&mut self, pid: i32);
    /// Pids with an attached observer. Drives the 2 s window-polling safety
    /// net and aged-observer renewal; never includes identity-only or
    /// app-element-only pids (see `OsAdapter::cached_pids`).
    fn observed_pids(&self) -> Vec<i32>;
    /// Replace observers attached longer than `older_than` (ADR-0010).
    /// Window retirement omits `AXObserverRemoveNotification` RPCs to avoid
    /// synchronous mach stalls on the event-loop thread, so the tick replaces
    /// aged observers on a ceiling interval and immediately re-enrolls the
    /// pid's cached windows on the fresh observer. The adapter owns the
    /// mechanics; the state owns the policy (interval and wake-blackout gate).
    fn refresh_aged_observers(&mut self, older_than: Duration);
}

/// Result of polling an app's `AXWindows` attribute.
/// Distinguishes a valid empty window list (`Answered(vec![])`, admissible death
/// evidence) from an AX failure (`NoAnswer`, e.g. post-wake blackout).
pub enum WindowListing {
    /// `AXWindows` succeeded; contents (possibly empty) are admissible death evidence.
    Answered(Vec<WindowId>),
    /// AX query failed; callers must not treat missing windows as closed.
    NoAnswer,
}

impl WindowListing {
    pub fn as_answered(&self) -> Option<&[WindowId]> {
        match self {
            WindowListing::Answered(listed) => Some(listed),
            WindowListing::NoAnswer => None,
        }
    }
}

pub trait OsAdapter: ObserverRegistry {
    fn running_app_pids(&self) -> Vec<i32>;
    fn frontmost_pid(&self) -> Option<i32>;
    /// Batched `AXWindows` poll; returns one listing per pid in order.
    fn poll_windows_for_pids(&self, pids: &[i32]) -> Vec<(i32, WindowListing)>;
    /// Non-mutating wake readiness probe: returns true when at least one PID
    /// answers with a non-empty manageable window listing, without mutating
    /// observer/element caches or authoritative poll history.
    fn probe_ax_ready(&self, pids: &[i32]) -> bool;
    fn poll_windows_for_pid(&self, pid: i32) -> WindowListing {
        self.poll_windows_for_pids(std::slice::from_ref(&pid))
            .into_iter()
            .next()
            .map(|(_, listing)| listing)
            .expect("one pid polled, one listing returned")
    }
    fn focused_window_for_pid(&self, pid: i32) -> Option<WindowId>;
    fn active_displays(&self) -> Vec<DisplayInfo>;
    /// Periodic topology-sync display query; adapters may reuse cached `NSScreen`
    /// insets when C-level display IDs/bounds match within the refresh interval.
    fn sync_displays(&self) -> Vec<DisplayInfo> {
        self.refresh_displays()
    }
    /// Force-refresh display geometry from the OS, bypassing caches.
    fn refresh_displays(&self) -> Vec<DisplayInfo> {
        self.active_displays()
    }
    fn primary_display_id(&self) -> u32;
    /// Per-display native-Space gate (`display id -> on first user desktop`), or
    /// `None` when unavailable (fail open; ADR-0007).
    fn displays_on_first_desktop(&self) -> Option<SpaceDesktopStates>;
    /// Write a layout rect. `top_edge_tile` marks a tiled window on the workspace's
    /// top row for display top-band clamp detection (never set for popups/overlays).
    fn set_window_rect(&self, window_id: WindowId, rect: Rect, top_edge_tile: bool)
        -> WriteOutcome;
    fn window_rect(&self, window_id: WindowId) -> Option<Rect>;
    /// Cached classification for a tracked window, or `None` if uncached/evicted.
    fn window_kind(&self, window_id: WindowId) -> Option<WindowClass>;
    fn window_title(&self, window_id: WindowId) -> Option<String>;
    /// Return evidence only when a nonempty, unique `AXIdentifier` is readable.
    fn window_identity(&self, _window_id: WindowId) -> Option<LiveWindowIdentity> {
        None
    }
    fn raise_window(&self, window_id: WindowId);
    fn focus_window(&self, window_id: WindowId);
    fn close_window(&self, window_id: WindowId);
    /// Hide windows at precomputed placements.
    fn hide_windows(&self, placements: &HashMap<WindowId, HidePlacement>);
    /// Batched hidden check (minimized, hidden in place, or Cmd-H app hidden).
    /// Uncached windows read as not hidden.
    fn windows_are_hidden(&self, window_ids: &[WindowId]) -> HashMap<WindowId, bool>;
    /// True when the window is in native fullscreen (`AXFullScreen`).
    fn window_is_fullscreen(&self, window_id: WindowId) -> bool;
    /// Idempotently release all OS-side resources cached for `window_id`.
    fn forget_window(&self, window_id: WindowId);
    /// Idempotently release all OS-side resources cached for `pid`; returns evicted element count.
    fn forget_pid(&self, pid: i32) -> usize;
    /// Evict cached elements where `is_tracked` is false (read-only predicate); returns count.
    fn prune_untracked_elements(&self, is_tracked: &dyn Fn(WindowId) -> bool) -> usize;
    /// All pids with any cached adapter resource (observer, app element, or identity).
    fn cached_pids(&self) -> Vec<i32> {
        self.observed_pids()
    }
    /// Non-AX liveness check for one pid (`proc_pidinfo` on macOS).
    fn is_pid_alive(&self, pid: i32) -> bool;
    /// Memoized identity lookup for a batch of pids.
    fn app_identities(&self, pids: &[i32]) -> HashMap<i32, AppIdentity>;
    fn app_identity(&self, pid: i32) -> AppIdentity {
        self.app_identities(std::slice::from_ref(&pid))
            .remove(&pid)
            .unwrap_or_default()
    }
    /// Uncached classification reading the window's current subrole and level.
    /// Returns `None` if the element cannot be resolved.
    fn window_class_fresh(&self, window_id: WindowId) -> Option<WindowClass>;
    /// Classify a passive left mouse-down coordinate `(x, y)` into a window,
    /// desktop, or ignored system UI target.
    fn classify_click(&self, _x: f64, _y: f64) -> ClickTarget {
        ClickTarget::SystemUi
    }
}

#[derive(Clone)]
pub struct DisplayInfo {
    pub id: u32,
    pub origin: (i32, i32),
    pub size: (u32, u32),
}

#[cfg(test)]
#[path = "tests/adapter.rs"]
mod tests;
