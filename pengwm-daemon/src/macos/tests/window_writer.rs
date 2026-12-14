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

#[test]
fn final_attempt_unchanged_readback_reports_pinned_not_ok() {
    let mut fake = FakeWriteBackend::new();
    let t = target();
    let first = Rect::new(150.0, 50.0, 800.0, 900.0);
    let stuck = Rect::new(125.0, 50.0, 800.0, 900.0);
    // Attempt 0 moves, attempt 1 moves to `stuck`, attempt 2 stays at `stuck`.
    // Must not issue a final-attempt nudge that exits the loop as WriteOutcome::Ok.
    fake.ax_rects.push_back(Some(first));
    fake.ax_rects.push_back(Some(stuck));
    fake.ax_rects.push_back(Some(stuck));
    fake.cg_frames.push_back(None);
    let mut backend = CellBackend::new(fake);

    assert_eq!(
        write_window_rect(&mut backend, t),
        WriteOutcome::Pinned {
            target: t,
            actual: stuck,
        }
    );
    assert!(
        !backend
            .borrow()
            .pos_calls
            .contains(&(stuck.x + 2.0, stuck.y + 2.0)),
        "no pointless wedge nudge when no retry attempt remains"
    );
}
