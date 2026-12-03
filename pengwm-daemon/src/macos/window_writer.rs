use pengwm_core::layout::{rects_close, Rect, WriteOutcome, LAYOUT_EPSILON, MIN_WIDTH_WEDGE_PX};

/// Window-server CG bounding tolerance on x, y, and height.
const CG_POS_HEIGHT_EPS: f64 = 4.0;
const ATTEMPTS: u32 = 3;
/// Readback change below this threshold across attempts means zero real progress.
const STABLE_EPS: f64 = 2.0;

/// FFI seam behind `write_window_rect`: owns raw element mutation, readbacks,
/// settability checks, CG frame lookups, and stale-element replacement so the
/// write/verify/retry policy runs in-process across real and fake backends.
pub(crate) trait WindowWriteBackend {
    fn set_position(&mut self, x: f64, y: f64) -> Result<(), String>;
    fn set_size(&mut self, width: f64, height: f64) -> Result<(), String>;
    fn ax_rect(&self) -> Option<Rect>;
    fn is_geometry_settable(&self) -> (bool, bool);
    fn cg_frame(&self) -> Option<Rect>;
    fn refresh_element(&mut self) -> bool;
    fn log_write_diagnostics(&self, _target: Rect, _outcome: &WriteOutcome) {}
    fn log_refresh_miss(&self, _target: Rect) {}
}

/// True when an AX transient error string signals a stale element reference.
pub(crate) fn is_stale_element_message(msg: &str) -> bool {
    msg.contains("kAXErrorInvalidUIElement")
}

/// Single WindowServer CG-grounding predicate shared by initial verification
/// and post-phantom refresh retries: exact on x/y/height within 4 px, and
/// permissive up to `MIN_WIDTH_WEDGE_PX` on width for min-width-wedged windows.
fn cg_matches_target(cg: Rect, target: Rect) -> bool {
    (cg.x - target.x).abs() < CG_POS_HEIGHT_EPS
        && (cg.y - target.y).abs() < CG_POS_HEIGHT_EPS
        && (cg.height - target.height).abs() < CG_POS_HEIGHT_EPS
        && (cg.width - target.width).abs() < MIN_WIDTH_WEDGE_PX
}

/// Execute one complete geometry write: up to 3 AX pos→size→pos attempts with
/// non-settable early bail and Sidecar wedge nudge, one stale-element refresh
/// retry, and WindowServer CG grounding with phantom-readback recovery.
pub(crate) fn write_window_rect(
    backend: &mut dyn WindowWriteBackend,
    target: Rect,
) -> WriteOutcome {
    let outcome = match attempt_ax_write(backend, target) {
        outcome @ (WriteOutcome::Ok | WriteOutcome::Pinned { .. } | WriteOutcome::Drift { .. }) => {
            if !outcome.is_ok() {
                backend.log_write_diagnostics(target, &outcome);
            }
            outcome
        }
        WriteOutcome::Gone => return WriteOutcome::Gone,
        WriteOutcome::Transient(msg) => {
            if !is_stale_element_message(&msg) {
                return WriteOutcome::Transient(msg);
            }
            log::warn!("stale element during geometry write, re-discovering");
            if backend.refresh_element() {
                attempt_ax_write(backend, target)
            } else {
                backend.log_refresh_miss(target);
                return WriteOutcome::Gone;
            }
        }
    };

    cg_ground_outcome(backend, target, outcome)
}

fn attempt_ax_write(backend: &mut dyn WindowWriteBackend, rect: Rect) -> WriteOutcome {
    let mut last_actual: Option<Rect> = None;
    let mut nudged = false;
    let mut wedge_actual: Option<Rect> = None;

    for attempt in 0..ATTEMPTS {
        if let Err(e) = backend.set_position(rect.x, rect.y) {
            return WriteOutcome::Transient(e);
        }
        if let Err(e) = backend.set_size(rect.width, rect.height) {
            return WriteOutcome::Transient(e);
        }
        // Size changes can shift position (frame-vs-content ordering).
        if let Err(e) = backend.set_position(rect.x, rect.y) {
            return WriteOutcome::Transient(e);
        }
        match backend.ax_rect() {
            Some(actual) if rects_close(actual, rect, LAYOUT_EPSILON) => return WriteOutcome::Ok,
            Some(actual) => {
                if attempt == 0 {
                    let (pos_settable, size_settable) = backend.is_geometry_settable();
                    if !pos_settable || !size_settable {
                        log::debug!(
                            "set_window_rect: window refuses geometry writes (position settable={}, size settable={}) target {:?} actual {:?} — not retrying",
                            pos_settable,
                            size_settable,
                            rect,
                            actual
                        );
                        return WriteOutcome::Pinned {
                            target: rect,
                            actual,
                        };
                    }
                }
                if let Some(w) = wedge_actual {
                    if rects_close(actual, w, STABLE_EPS) {
                        log::debug!(
                            "set_window_rect pinned attempt {}/{} target {:?} actual {:?} (unchanged even after wedge nudge)",
                            attempt + 1,
                            ATTEMPTS,
                            rect,
                            actual
                        );
                        return WriteOutcome::Pinned {
                            target: rect,
                            actual,
                        };
                    }
                }
                if let Some(prev) = last_actual {
                    if rects_close(prev, actual, STABLE_EPS) {
                        if !nudged {
                            // Observed on AirPlay Sidecar displays: one same-display
                            // 2px nudge unlocks cross-display geometry writes.
                            nudged = true;
                            wedge_actual = Some(actual);
                            last_actual = None;
                            let nudge_x = actual.x + 2.0;
                            let nudge_y = actual.y + 2.0;
                            let _ = backend.set_position(nudge_x, nudge_y);
                            log::debug!(
                                "set_window_rect: unchanged readback detected, wedge nudge attempt -> ({:.1}, {:.1}) (target {:?}, actual {:?})",
                                nudge_x,
                                nudge_y,
                                rect,
                                actual
                            );
                            continue;
                        }
                        log::debug!(
                            "set_window_rect pinned attempt {}/{} target {:?} actual {:?} (unchanged even after nudge, bailing)",
                            attempt + 1,
                            ATTEMPTS,
                            rect,
                            actual
                        );
                        return WriteOutcome::Pinned {
                            target: rect,
                            actual,
                        };
                    }
                }
                log::debug!(
                    "set_window_rect drift attempt {}/{} target {:?} actual {:?}",
                    attempt + 1,
                    ATTEMPTS,
                    rect,
                    actual
                );
                last_actual = Some(actual);
            }
            None => return WriteOutcome::Ok,
        }
    }

    match last_actual {
        Some(actual) => WriteOutcome::Drift {
            target: rect,
            actual,
        },
        None => WriteOutcome::Ok,
    }
}

fn cg_ground_outcome(
    backend: &mut dyn WindowWriteBackend,
    target: Rect,
    outcome: WriteOutcome,
) -> WriteOutcome {
    if !matches!(
        outcome,
        WriteOutcome::Ok | WriteOutcome::Pinned { .. } | WriteOutcome::Drift { .. }
    ) {
        return outcome;
    }
    let Some(cg) = backend.cg_frame() else {
        return outcome;
    };
    match &outcome {
        WriteOutcome::Ok => {
            if cg_matches_target(cg, target) {
                outcome
            } else {
                log::warn!(
                    "cg_ground: AX-claimed {:?} but CG really sits {:?} — phantom readback",
                    target,
                    cg
                );
                retry_after_phantom(backend, target, cg)
            }
        }
        WriteOutcome::Pinned { actual, .. } | WriteOutcome::Drift { actual, .. } => {
            if cg_matches_target(cg, target) {
                WriteOutcome::Ok
            } else {
                retry_after_phantom(backend, target, *actual)
            }
        }
        _ => outcome,
    }
}

fn retry_after_phantom(
    backend: &mut dyn WindowWriteBackend,
    target: Rect,
    fallback_actual: Rect,
) -> WriteOutcome {
    log::warn!("cg_ground: re-resolving element after phantom verdict");
    if !backend.refresh_element() {
        return WriteOutcome::Pinned {
            target,
            actual: fallback_actual,
        };
    }
    let retry = attempt_ax_write(backend, target);
    match retry {
        WriteOutcome::Ok => match backend.cg_frame() {
            Some(cg) if cg_matches_target(cg, target) => WriteOutcome::Ok,
            Some(cg) => WriteOutcome::Pinned { target, actual: cg },
            None => WriteOutcome::Pinned {
                target,
                actual: fallback_actual,
            },
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct FakeWriteBackend {
        pos_results: VecDeque<Result<(), String>>,
        size_results: VecDeque<Result<(), String>>,
        ax_rects: VecDeque<Option<Rect>>,
        settable: (bool, bool),
        cg_frames: VecDeque<Option<Rect>>,
        refresh_results: VecDeque<bool>,
        pos_calls: Vec<(f64, f64)>,
        size_calls: Vec<(f64, f64)>,
        refreshes: usize,
        diagnostics_logged: usize,
        refresh_misses_logged: usize,
    }

    impl FakeWriteBackend {
        fn new() -> Self {
            Self {
                pos_results: VecDeque::new(),
                size_results: VecDeque::new(),
                ax_rects: VecDeque::new(),
                settable: (true, true),
                cg_frames: VecDeque::new(),
                refresh_results: VecDeque::new(),
                pos_calls: Vec::new(),
                size_calls: Vec::new(),
                refreshes: 0,
                diagnostics_logged: 0,
                refresh_misses_logged: 0,
            }
        }
    }

    impl WindowWriteBackend for FakeWriteBackend {
        fn set_position(&mut self, x: f64, y: f64) -> Result<(), String> {
            self.pos_calls.push((x, y));
            self.pos_results.pop_front().unwrap_or(Ok(()))
        }

        fn set_size(&mut self, width: f64, height: f64) -> Result<(), String> {
            self.size_calls.push((width, height));
            self.size_results.pop_front().unwrap_or(Ok(()))
        }

        fn ax_rect(&self) -> Option<Rect> {
            unreachable!("tests override via interior-mutable RefCell")
        }

        fn is_geometry_settable(&self) -> (bool, bool) {
            self.settable
        }

        fn cg_frame(&self) -> Option<Rect> {
            unreachable!("tests override via interior-mutable RefCell")
        }

        fn refresh_element(&mut self) -> bool {
            self.refreshes += 1;
            self.refresh_results.pop_front().unwrap_or(false)
        }

        fn log_write_diagnostics(&self, _target: Rect, _outcome: &WriteOutcome) {}
        fn log_refresh_miss(&self, _target: Rect) {}
    }

    struct CellBackend(std::cell::RefCell<FakeWriteBackend>);

    impl CellBackend {
        fn new(inner: FakeWriteBackend) -> Self {
            Self(std::cell::RefCell::new(inner))
        }

        fn borrow(&self) -> std::cell::Ref<'_, FakeWriteBackend> {
            self.0.borrow()
        }
    }

    impl WindowWriteBackend for CellBackend {
        fn set_position(&mut self, x: f64, y: f64) -> Result<(), String> {
            self.0.borrow_mut().set_position(x, y)
        }

        fn set_size(&mut self, width: f64, height: f64) -> Result<(), String> {
            self.0.borrow_mut().set_size(width, height)
        }

        fn ax_rect(&self) -> Option<Rect> {
            self.0.borrow_mut().ax_rects.pop_front().flatten()
        }

        fn is_geometry_settable(&self) -> (bool, bool) {
            self.0.borrow().settable
        }

        fn cg_frame(&self) -> Option<Rect> {
            self.0.borrow_mut().cg_frames.pop_front().flatten()
        }

        fn refresh_element(&mut self) -> bool {
            self.0.borrow_mut().refresh_element()
        }

        fn log_write_diagnostics(&self, _target: Rect, _outcome: &WriteOutcome) {
            self.0.borrow_mut().diagnostics_logged += 1;
        }

        fn log_refresh_miss(&self, _target: Rect) {
            self.0.borrow_mut().refresh_misses_logged += 1;
        }
    }

    fn target() -> Rect {
        Rect::new(100.0, 50.0, 800.0, 900.0)
    }

    #[test]
    fn immediate_ax_and_cg_convergence_succeeds_in_one_attempt() {
        let mut fake = FakeWriteBackend::new();
        let t = target();
        fake.ax_rects
            .push_back(Some(Rect::new(104.0, 52.0, 800.0, 900.0)));
        fake.cg_frames.push_back(Some(t));
        let mut backend = CellBackend::new(fake);

        assert_eq!(write_window_rect(&mut backend, t), WriteOutcome::Ok);
        assert_eq!(backend.borrow().size_calls.len(), 1);
        assert_eq!(backend.borrow().pos_calls.len(), 2);
        assert_eq!(backend.borrow().refreshes, 0);
    }

    #[test]
    fn frame_vs_content_shift_converges_on_second_attempt() {
        let mut fake = FakeWriteBackend::new();
        let t = target();
        fake.ax_rects
            .push_back(Some(Rect::new(140.0, 50.0, 800.0, 900.0)));
        fake.ax_rects.push_back(Some(t));
        fake.cg_frames.push_back(Some(t));
        let mut backend = CellBackend::new(fake);

        assert_eq!(write_window_rect(&mut backend, t), WriteOutcome::Ok);
        assert_eq!(backend.borrow().size_calls.len(), 2);
    }

    #[test]
    fn non_settable_geometry_bails_as_pinned_after_attempt_zero() {
        let mut fake = FakeWriteBackend::new();
        let t = target();
        let stuck = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        fake.settable = (true, false);
        fake.ax_rects.push_back(Some(stuck));
        fake.cg_frames.push_back(Some(stuck));
        fake.refresh_results.push_back(false);
        let mut backend = CellBackend::new(fake);

        assert_eq!(
            write_window_rect(&mut backend, t),
            WriteOutcome::Pinned {
                target: t,
                actual: stuck
            }
        );
        // Only 1 AX attempt instead of 3, and diagnostics were logged.
        assert_eq!(backend.borrow().size_calls.len(), 1);
        assert_eq!(backend.borrow().diagnostics_logged, 1);
    }

    #[test]
    fn sidecar_wedge_nudge_unlocks_unchanged_readback() {
        let mut fake = FakeWriteBackend::new();
        let t = target();
        let wedged = Rect::new(2000.0, 100.0, 600.0, 700.0);
        // Attempt 0 & 1 both read wedged -> triggers 2px nudge, attempt 2 converges.
        fake.ax_rects.push_back(Some(wedged));
        fake.ax_rects.push_back(Some(wedged));
        fake.ax_rects.push_back(Some(t));
        fake.cg_frames.push_back(Some(t));
        let mut backend = CellBackend::new(fake);

        assert_eq!(write_window_rect(&mut backend, t), WriteOutcome::Ok);
        assert_eq!(backend.borrow().size_calls.len(), 3);
        assert!(
            backend
                .borrow()
                .pos_calls
                .contains(&(wedged.x + 2.0, wedged.y + 2.0)),
            "same-display 2px nudge must fire between attempts 1 and 2"
        );
    }

    #[test]
    fn non_unlockable_clamp_returns_pinned_instead_of_drift() {
        let mut fake = FakeWriteBackend::new();
        let t = target();
        let clamped = Rect::new(100.0, 75.0, 800.0, 875.0);
        // Attempt 0, 1, and post-nudge attempt 2 all stay clamped at the same spot.
        fake.ax_rects.push_back(Some(clamped));
        fake.ax_rects.push_back(Some(clamped));
        fake.ax_rects.push_back(Some(clamped));
        fake.cg_frames.push_back(Some(clamped));
        fake.refresh_results.push_back(false);
        let mut backend = CellBackend::new(fake);

        assert_eq!(
            write_window_rect(&mut backend, t),
            WriteOutcome::Pinned {
                target: t,
                actual: clamped
            }
        );
    }

    #[test]
    fn shifting_drift_returns_drift_when_cg_unavailable() {
        let mut fake = FakeWriteBackend::new();
        let t = target();
        fake.ax_rects
            .push_back(Some(Rect::new(150.0, 50.0, 800.0, 900.0)));
        fake.ax_rects
            .push_back(Some(Rect::new(130.0, 50.0, 800.0, 900.0)));
        fake.ax_rects
            .push_back(Some(Rect::new(115.0, 50.0, 800.0, 900.0)));
        fake.cg_frames.push_back(None);
        let mut backend = CellBackend::new(fake);

        assert_eq!(
            write_window_rect(&mut backend, t),
            WriteOutcome::Drift {
                target: t,
                actual: Rect::new(115.0, 50.0, 800.0, 900.0),
            }
        );
    }

    #[test]
    fn stale_element_refreshes_once_or_reports_gone() {
        let mut fake = FakeWriteBackend::new();
        let t = target();
        fake.pos_results
            .push_back(Err("AX error: kAXErrorInvalidUIElement".into()));
        fake.refresh_results.push_back(true);
        fake.ax_rects.push_back(Some(t));
        fake.cg_frames.push_back(Some(t));
        let mut backend = CellBackend::new(fake);

        assert_eq!(write_window_rect(&mut backend, t), WriteOutcome::Ok);
        assert_eq!(backend.borrow().refreshes, 1);

        // Refresh miss turns stale error into Gone.
        let mut miss_fake = FakeWriteBackend::new();
        miss_fake
            .size_results
            .push_back(Err("kAXErrorInvalidUIElement".into()));
        miss_fake.refresh_results.push_back(false);
        let mut miss_backend = CellBackend::new(miss_fake);

        assert_eq!(write_window_rect(&mut miss_backend, t), WriteOutcome::Gone);
        assert_eq!(miss_backend.borrow().refresh_misses_logged, 1);
    }

    #[test]
    fn non_stale_transient_error_returns_without_refresh() {
        let mut fake = FakeWriteBackend::new();
        fake.size_results
            .push_back(Err("kAXErrorCannotComplete".into()));
        let mut backend = CellBackend::new(fake);

        assert_eq!(
            write_window_rect(&mut backend, target()),
            WriteOutcome::Transient("kAXErrorCannotComplete".into())
        );
        assert_eq!(backend.borrow().refreshes, 0);
    }

    #[test]
    fn cg_width_wedge_promotes_narrow_pin_to_ok() {
        let mut fake = FakeWriteBackend::new();
        let t = Rect::new(100.0, 50.0, 580.0, 900.0);
        // Wider than target by 25px (< MIN_WIDTH_WEDGE_PX = 40px), x/y/height match.
        let wedged_width = Rect::new(100.0, 50.0, 605.0, 900.0);
        fake.ax_rects.push_back(Some(wedged_width));
        fake.ax_rects.push_back(Some(wedged_width));
        fake.ax_rects.push_back(Some(wedged_width));
        fake.cg_frames.push_back(Some(wedged_width));
        let mut backend = CellBackend::new(fake);

        assert_eq!(write_window_rect(&mut backend, t), WriteOutcome::Ok);
        assert_eq!(backend.borrow().refreshes, 0);
    }

    #[test]
    fn phantom_ax_readback_refreshes_and_enforces_full_cg_tolerance_on_retry() {
        let mut fake = FakeWriteBackend::new();
        let t = target();
        let parked = Rect::new(1900.0, 1070.0, 800.0, 900.0);
        // Initial element claims Ok, but CG is far away -> refresh + retry succeeds.
        fake.ax_rects.push_back(Some(t));
        fake.cg_frames.push_back(Some(parked));
        fake.refresh_results.push_back(true);
        fake.ax_rects.push_back(Some(t));
        fake.cg_frames.push_back(Some(t));
        let mut backend = CellBackend::new(fake);

        assert_eq!(write_window_rect(&mut backend, t), WriteOutcome::Ok);
        assert_eq!(backend.borrow().refreshes, 1);

        // Regression test: on retry, CG matching x/y but failing height (or width >= 40)
        // must report Pinned, never Ok.
        let mut bad_height_fake = FakeWriteBackend::new();
        bad_height_fake.ax_rects.push_back(Some(t));
        bad_height_fake.cg_frames.push_back(Some(parked));
        bad_height_fake.refresh_results.push_back(true);
        bad_height_fake.ax_rects.push_back(Some(t));
        let short_cg = Rect::new(t.x, t.y, t.width, t.height - 60.0);
        bad_height_fake.cg_frames.push_back(Some(short_cg));
        let mut bad_height = CellBackend::new(bad_height_fake);

        assert_eq!(
            write_window_rect(&mut bad_height, t),
            WriteOutcome::Pinned {
                target: t,
                actual: short_cg
            }
        );
    }
}
