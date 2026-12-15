use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pengwm_core::layout::{Rect, LAYOUT_EPSILON};
use pengwm_core::tree::WindowId;
use pengwm_core::workspace::position_of_window;

use super::layout_writer::DisplacementCheck;
use super::StateManager;
use crate::adapter::ClickTarget;

const SWAP_HOLD_DURATION: Duration = Duration::from_secs(2);
const DRAG_IDLE_TIMEOUT: Duration = Duration::from_millis(500);

const PHASE_IDLE: u8 = 0;
const PHASE_PRESSED: u8 = 1;
const PHASE_DRAGGING: u8 = 2;

const PHASE_MASK: u64 = 0b11;
const GEN_SHIFT: u32 = 2;

/// Lock-free atomic pointer press/drag signal shared between the passive
/// `ClickTap` on the main `CFRunLoop` and `StateManager`'s drag tracker.
///
/// Packs generation (upper 62 bits) and pointer phase (lower 2 bits) into a
/// single `AtomicU64` so press/drag/release/invalidate transitions are
/// tear-free. Defaults to `tap_available = false` (fail-closed) until
/// `ClickTap` successfully registers on the run loop.
pub struct PointerDragSignal {
    state: AtomicU64,
    tap_available: AtomicBool,
}

impl PointerDragSignal {
    pub fn new() -> Self {
        Self {
            state: AtomicU64::new(PHASE_IDLE as u64),
            tap_available: AtomicBool::new(false),
        }
    }

    #[inline]
    fn pack(gen: u64, phase: u8) -> u64 {
        (gen << GEN_SHIFT) | (phase as u64 & PHASE_MASK)
    }

    #[inline]
    fn unpack(raw: u64) -> (u64, u8) {
        (raw >> GEN_SHIFT, (raw & PHASE_MASK) as u8)
    }

    pub fn set_tap_available(&self, available: bool) {
        self.tap_available.store(available, Ordering::SeqCst);
    }

    pub fn is_tap_available(&self) -> bool {
        self.tap_available.load(Ordering::SeqCst)
    }

    /// Start a new left mouse press, incrementing generation and transitioning
    /// to `Pressed`.
    pub fn begin_press(&self) -> u64 {
        let mut cur = self.state.load(Ordering::SeqCst);
        loop {
            let (gen, _) = Self::unpack(cur);
            let next_gen = gen.wrapping_add(1);
            let next = Self::pack(next_gen, PHASE_PRESSED);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return next_gen,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Transition `Pressed -> Dragging` at most once per press. Returns
    /// `Some(gen)` on that first transition and `None` on subsequent drag
    /// events or when not `Pressed`.
    pub fn mark_dragged(&self) -> Option<u64> {
        let mut cur = self.state.load(Ordering::SeqCst);
        loop {
            let (gen, phase) = Self::unpack(cur);
            if phase != PHASE_PRESSED {
                return None;
            }
            let next = Self::pack(gen, PHASE_DRAGGING);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Some(gen),
                Err(actual) => cur = actual,
            }
        }
    }

    /// End the active press, returning the current generation.
    pub fn end_press(&self) -> u64 {
        let mut cur = self.state.load(Ordering::SeqCst);
        loop {
            let (gen, _) = Self::unpack(cur);
            let next = Self::pack(gen, PHASE_IDLE);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return gen,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Bump generation and reset phase to `Idle` (e.g. on tap disablement or
    /// drop).
    pub fn invalidate(&self) {
        let mut cur = self.state.load(Ordering::SeqCst);
        loop {
            let (gen, _) = Self::unpack(cur);
            let next = Self::pack(gen.wrapping_add(1), PHASE_IDLE);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// True only when the passive tap is active, the generation matches `gen`,
    /// and the pointer phase is `Dragging`.
    pub fn is_dragging(&self, gen: u64) -> bool {
        if !self.tap_available.load(Ordering::SeqCst) {
            return false;
        }
        let (cur_gen, phase) = Self::unpack(self.state.load(Ordering::SeqCst));
        cur_gen == gen && phase == PHASE_DRAGGING
    }
}

impl Default for PointerDragSignal {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PointerPress {
    gen: u64,
    window_id: WindowId,
    consumed: bool,
}

#[derive(Debug, Clone, Copy)]
struct ActiveDrag {
    window_id: WindowId,
    workspace_idx: usize,
    press_gen: u64,
    overlap_target: Option<WindowId>,
    overlap_start: Option<Instant>,
    last_move: Instant,
    pending_snap_back: bool,
}

/// Coherent drag-to-swap state owned by `StateManager`, grounded in passive
/// pointer events via [`PointerDragSignal`].
pub struct DragState {
    signal: Arc<PointerDragSignal>,
    pointer: Option<PointerPress>,
    active: Option<ActiveDrag>,
}

impl DragState {
    pub fn new() -> Self {
        Self {
            signal: Arc::new(PointerDragSignal::new()),
            pointer: None,
            active: None,
        }
    }

    pub fn signal(&self) -> Arc<PointerDragSignal> {
        Arc::clone(&self.signal)
    }

    pub fn drag_window(&self) -> Option<WindowId> {
        self.active.map(|a| a.window_id)
    }

    #[cfg(test)]
    pub fn overlap_target(&self) -> Option<WindowId> {
        self.active.and_then(|a| a.overlap_target)
    }

    #[cfg(test)]
    pub fn is_idle(&self) -> bool {
        self.active.is_none()
    }

    #[cfg(test)]
    pub(super) fn has_pointer_press(&self) -> bool {
        self.pointer.is_some()
    }

    pub fn clear(&mut self) {
        self.pointer = None;
        self.active = None;
    }

    fn clear_active_for_window(&mut self, window_id: WindowId) {
        if self.active.is_some_and(|a| a.window_id == window_id) {
            self.active = None;
        }
    }
}

impl Default for DragState {
    fn default() -> Self {
        Self::new()
    }
}

impl StateManager {
    pub fn pointer_drag_signal(&self) -> Arc<PointerDragSignal> {
        self.drag.signal()
    }

    /// Record pointer press intent from the single `classify_click` result in
    /// `state::focus`.
    pub(super) fn on_mouse_clicked_classified(
        &mut self,
        target: ClickTarget,
        gen: u64,
        now: Instant,
    ) {
        match target {
            ClickTarget::Window { window_id, .. } => {
                if let Some(drag) = self
                    .drag
                    .active
                    .filter(|a| a.window_id != window_id || a.press_gen != gen)
                {
                    self.drag.active = None;
                    self.complete_drag_with_snap_back(drag, now);
                }
                self.drag.pointer = Some(PointerPress {
                    gen,
                    window_id,
                    consumed: false,
                });
            }
            ClickTarget::Desktop { .. } | ClickTarget::SystemUi => {
                self.drag.pointer = None;
                if let Some(drag) = self.drag.active.take() {
                    self.complete_drag_with_snap_back(drag, now);
                }
            }
        }
    }

    pub fn on_mouse_drag_started(&mut self, _gen: u64) {
        // `PointerDragSignal::is_dragging(gen)` is the single authoritative
        // drag-phase check so a dropped one-shot `MouseDragStarted` never
        // blocks legitimate drag arming.
    }

    pub fn on_mouse_released(&mut self, gen: u64) {
        self.on_mouse_released_at(gen, Instant::now());
    }

    pub(super) fn on_mouse_released_at(&mut self, gen: u64, now: Instant) {
        if self.drag.pointer.is_some_and(|p| p.gen <= gen) {
            self.drag.pointer = None;
        }
        let Some(drag) = self.drag.active else {
            return;
        };
        if drag.press_gen > gen {
            return;
        }
        self.drag.active = None;
        self.complete_drag_with_snap_back(drag, now);
    }

    pub fn on_mouse_drag_cancelled(&mut self) {
        self.on_mouse_drag_cancelled_at(Instant::now());
    }

    pub(super) fn on_mouse_drag_cancelled_at(&mut self, now: Instant) {
        self.drag.pointer = None;
        if let Some(drag) = self.drag.active.take() {
            self.complete_drag_with_snap_back(drag, now);
        }
    }

    fn complete_drag_with_snap_back(&mut self, drag: ActiveDrag, now: Instant) {
        if self.may_judge_ax("drag snap-back", now)
            && self.drag_workspace_eligible(drag.workspace_idx, drag.window_id)
        {
            self.apply_layout_at(drag.workspace_idx, now);
        }
    }

    /// Evaluate a `WindowMoved` notification as a drag gesture after
    /// `LayoutWriter::note_displaced` runs.
    pub(super) fn handle_window_moved_for_drag(
        &mut self,
        window_id: WindowId,
        rect: Rect,
        displacement: DisplacementCheck,
        now: Instant,
    ) {
        if !self.may_judge_ax("drag move", now) {
            self.drag.clear_active_for_window(window_id);
            return;
        }
        if !displacement.past_grace {
            // Keep `pointer` intact so a drag begun during DISPLACE_GRACE
            // arms on the first move after the grace window expires.
            self.drag.clear_active_for_window(window_id);
            return;
        }
        let Some(pointer) = self.drag.pointer else {
            if let Some(drag) = self.drag.active.filter(|a| a.window_id == window_id) {
                self.drag.active = None;
                self.complete_drag_with_snap_back(drag, now);
            }
            return;
        };
        if pointer.window_id != window_id || pointer.consumed {
            self.drag.clear_active_for_window(window_id);
            return;
        }
        if !self.drag.signal.is_dragging(pointer.gen) {
            // Signal ended or was invalidated before a queued `WindowMoved`
            // ran (e.g. `end_press()` happened ahead of `MouseReleased`):
            // clear overlap immediately and restore the bound workspace.
            if let Some(drag) = self.drag.active.filter(|a| a.window_id == window_id) {
                self.drag.active = None;
                self.complete_drag_with_snap_back(drag, now);
            }
            return;
        }
        let Some(ws_idx) = position_of_window(&self.workspaces, window_id) else {
            self.drag.clear_active_for_window(window_id);
            return;
        };
        if !self.drag_workspace_eligible(ws_idx, window_id) {
            self.drag.clear_active_for_window(window_id);
            return;
        }

        let rects = self.workspaces[ws_idx].layout_tiled(self.gap_inner, self.gap_outer);
        let Some(&target_rect) = rects.get(&window_id) else {
            self.drag.clear_active_for_window(window_id);
            return;
        };
        let pos_moved = (rect.x - target_rect.x).abs() > LAYOUT_EPSILON
            || (rect.y - target_rect.y).abs() > LAYOUT_EPSILON;
        let already_armed = self.drag.active.is_some_and(|a| {
            a.window_id == window_id && a.press_gen == pointer.gen && a.workspace_idx == ws_idx
        });

        if !pos_moved {
            if let Some(active) = self.drag.active.as_mut().filter(|_| already_armed) {
                active.last_move = now;
                active.overlap_target = None;
                active.overlap_start = None;
                active.pending_snap_back = false;
            }
            return;
        }

        let cx = rect.x + rect.width / 2.0;
        let cy = rect.y + rect.height / 2.0;
        let new_target = pengwm_core::layout::window_at_point(&rects, cx, cy, window_id);

        if already_armed {
            if let Some(active) = self.drag.active.as_mut() {
                active.last_move = now;
                active.pending_snap_back = false;
                match (active.overlap_target, new_target) {
                    (Some(t), Some(nt)) if t == nt => {}
                    (_, Some(nt)) => {
                        active.overlap_target = Some(nt);
                        active.overlap_start = Some(now);
                    }
                    (_, None) => {
                        active.overlap_target = None;
                        active.overlap_start = None;
                    }
                }
            }
        } else {
            self.drag.active = Some(ActiveDrag {
                window_id,
                workspace_idx: ws_idx,
                press_gen: pointer.gen,
                overlap_target: new_target,
                overlap_start: new_target.map(|_| now),
                last_move: now,
                pending_snap_back: false,
            });
        }
    }

    /// Tick-driven drag state progression: verifies wake/workspace guards,
    /// commits 2 s hold swaps after re-verifying live signal and geometry, and
    /// triggers SnapBack on release/idle.
    pub(super) fn advance_drag_at(&mut self, now: Instant) {
        let Some(mut drag) = self.drag.active else {
            return;
        };
        if !self.may_judge_ax("drag tick", now)
            || !self.drag_workspace_eligible(drag.workspace_idx, drag.window_id)
        {
            self.drag.active = None;
            return;
        }

        // Catch lost `MouseReleased` or tap disablement on any tick.
        if !self.drag.signal.is_dragging(drag.press_gen) {
            drag.overlap_target = None;
            drag.overlap_start = None;
            drag.pending_snap_back = true;
        } else if let Some(target) = drag.overlap_target {
            if let Some(start) = drag.overlap_start {
                if now.saturating_duration_since(start) >= SWAP_HOLD_DURATION {
                    if self.workspaces[drag.workspace_idx]
                        .find_window(target)
                        .is_none()
                    {
                        drag.overlap_target = None;
                        drag.overlap_start = None;
                        drag.pending_snap_back = true;
                    } else {
                        let rects = self.workspaces[drag.workspace_idx]
                            .layout_tiled(self.gap_inner, self.gap_outer);
                        let live_hit = self.os.window_rect(drag.window_id).map(|live| {
                            let cx = live.x + live.width / 2.0;
                            let cy = live.y + live.height / 2.0;
                            pengwm_core::layout::window_at_point(&rects, cx, cy, drag.window_id)
                        });
                        match live_hit {
                            Some(Some(hit)) if hit == target => {
                                if self.workspaces[drag.workspace_idx]
                                    .swap_windows_by_id(drag.window_id, target)
                                {
                                    if let Some(pointer) = self.drag.pointer.as_mut() {
                                        if pointer.gen == drag.press_gen {
                                            pointer.consumed = true;
                                        }
                                    }
                                    self.drag.active = None;
                                    self.apply_layout_at(drag.workspace_idx, now);
                                    return;
                                }
                                self.drag.active = None;
                                return;
                            }
                            Some(Some(hit)) => {
                                drag.overlap_target = Some(hit);
                                drag.overlap_start = Some(now);
                                self.drag.active = Some(drag);
                                return;
                            }
                            Some(None) => {
                                drag.overlap_target = None;
                                drag.overlap_start = None;
                                drag.pending_snap_back = true;
                            }
                            None => {
                                // Unreadable live geometry at the swap deadline:
                                // fail closed — never swap on stale evidence.
                                self.drag.active = None;
                                return;
                            }
                        }
                    }
                }
            }
        }

        let should_snap_back = drag.pending_snap_back
            || (drag.overlap_target.is_none()
                && now.saturating_duration_since(drag.last_move) >= DRAG_IDLE_TIMEOUT);
        if should_snap_back {
            self.drag.active = None;
            self.apply_layout_at(drag.workspace_idx, now);
        } else {
            self.drag.active = Some(drag);
        }
    }

    pub(super) fn cancel_drag(&mut self) {
        self.drag.clear();
    }

    pub(super) fn cancel_drag_for_workspace(&mut self, workspace_idx: usize) {
        let cleared_active_wid = self
            .drag
            .active
            .filter(|a| a.workspace_idx == workspace_idx)
            .map(|a| a.window_id);
        if cleared_active_wid.is_some() {
            self.drag.active = None;
        }
        if let Some(pointer) = self.drag.pointer {
            let in_ws = cleared_active_wid == Some(pointer.window_id)
                || self
                    .workspaces
                    .get(workspace_idx)
                    .is_some_and(|ws| ws.owns(pointer.window_id));
            if in_ws {
                self.drag.pointer = None;
            }
        }
    }

    pub(super) fn cancel_drag_for_display(&mut self, display_id: u32) {
        let on_display = |ws_idx: usize| {
            self.workspaces
                .get(ws_idx)
                .is_some_and(|ws| ws.monitor_id == display_id)
        };
        let cleared_active_wid = self
            .drag
            .active
            .filter(|a| on_display(a.workspace_idx))
            .map(|a| a.window_id);
        if cleared_active_wid.is_some() {
            self.drag.active = None;
        }
        if let Some(pointer) = self.drag.pointer {
            let on_this_display = cleared_active_wid == Some(pointer.window_id)
                || position_of_window(&self.workspaces, pointer.window_id).is_some_and(on_display);
            if on_this_display {
                self.drag.pointer = None;
            }
        }
    }

    pub(super) fn cancel_drag_for_window(&mut self, window_id: WindowId) {
        if self
            .drag
            .active
            .is_some_and(|a| a.window_id == window_id || a.overlap_target == Some(window_id))
        {
            self.drag.active = None;
        }
        if self.drag.pointer.is_some_and(|p| p.window_id == window_id) {
            self.drag.pointer = None;
        }
    }

    fn drag_workspace_eligible(&self, workspace_idx: usize, window_id: WindowId) -> bool {
        let Some(ws) = self.workspaces.get(workspace_idx) else {
            return false;
        };
        self.displays.is_visible(workspace_idx, &self.workspaces)
            && self.workspace_may_act(workspace_idx)
            && ws.magnified.is_none()
            && ws.find_window(window_id).is_some()
    }
}

#[cfg(test)]
#[path = "tests/unit/drag.rs"]
mod tests;
