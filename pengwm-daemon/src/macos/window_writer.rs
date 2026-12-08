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
#[path = "tests/window_writer.rs"]
mod tests;
