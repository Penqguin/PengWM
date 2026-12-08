//! Release update check scheduled on thread 0 with zero idle threads.
//! Polls `pengwm_core::release` on a short-lived ephemeral worker only when
//! due (6-hour cadence while `menubar.enabled == true`), so the network never
//! touches thread 0 and disabling the menubar stops future checks at once.
//! A user's "Not now" verdict for one tag (`skip-update` in `$PENGWM_HOME`)
//! keeps that tag quiet; a different tag re-arms the ask.
//!
//! Version source: this crate's own `CARGO_PKG_VERSION`. The workspace does
//! NOT pin versions (`workspace.package` is unused), so pengwm-core and
//! pengwm-daemon carry their own `version` field kept in sync manually —
//! release tags and this comparison depend on that staying true.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pengwm_core::release;

pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// Name of the "Not now" verdict file in `$PENGWM_HOME`. One line: the
/// skipped release tag. See `write_skipped_tag`.
const SKIP_FILE_NAME: &str = "skip-update";

/// Release tag of a strictly newer PengWM release, if the update check found one.
pub type UpdateState = Arc<Mutex<Option<String>>>;

/// Thread-0 cadence tracker for release checks. Spawns a short-lived ephemeral
/// `std::thread` only when `enabled` is true and [`CHECK_INTERVAL`] has elapsed.
pub struct UpdateScheduler {
    latest: UpdateState,
    in_flight: Arc<AtomicBool>,
    last_check: Option<Instant>,
}

impl UpdateScheduler {
    pub fn new(latest: UpdateState) -> Self {
        Self {
            latest,
            in_flight: Arc::new(AtomicBool::new(false)),
            last_check: None,
        }
    }

    /// True when `enabled`, no check is currently in flight, and either no
    /// check has run yet or at least [`CHECK_INTERVAL`] has elapsed.
    pub fn is_due(&self, enabled: bool, now: Instant) -> bool {
        if !enabled || self.in_flight.load(Ordering::Acquire) {
            return false;
        }
        self.last_check
            .is_none_or(|at| now.saturating_duration_since(at) >= CHECK_INTERVAL)
    }

    /// Check if due at `Instant::now()` and, if so, dispatch one ephemeral worker.
    pub fn tick(&mut self, enabled: bool) -> bool {
        self.tick_at(enabled, Instant::now())
    }

    /// Check if due at `now` and spawn a short-lived worker thread for `release::check`.
    pub fn tick_at(&mut self, enabled: bool, now: Instant) -> bool {
        if !self.is_due(enabled, now) {
            return false;
        }
        if self.in_flight.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.last_check = Some(now);
        let latest = Arc::clone(&self.latest);
        let in_flight = Arc::clone(&self.in_flight);
        match std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                struct ResetInFlight(Arc<AtomicBool>);
                impl Drop for ResetInFlight {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _reset = ResetInFlight(in_flight);
                check(&latest);
            }) {
            Ok(_) => true,
            Err(e) => {
                self.in_flight.store(false, Ordering::Release);
                log::warn!("failed to spawn update-check thread: {e}");
                false
            }
        }
    }
}

fn check(latest: &Mutex<Option<String>>) {
    match release::check(env!("CARGO_PKG_VERSION")) {
        release::UpdateCheck::UpdateAvailable { latest: tag } => {
            let skipped = read_skipped_tag();
            if is_skipped(&tag, &skipped) {
                log::debug!("update {tag} is skipped by user verdict; staying quiet");
                *latest.lock().unwrap() = None;
            } else {
                log::info!(
                    "update available: {tag} (running {})",
                    env!("CARGO_PKG_VERSION")
                );
                *latest.lock().unwrap() = Some(tag);
            }
        }
        release::UpdateCheck::UpToDate { latest } => {
            log::debug!(
                "no newer release than {} (latest {latest})",
                env!("CARGO_PKG_VERSION")
            );
        }
        release::UpdateCheck::Failed { reason } => {
            log::debug!("update check failed: {reason}");
        }
    }
}

/// `$PENGWM_HOME/skip-update` — the file recording a declined release.
fn skip_file_path() -> Option<PathBuf> {
    pengwm_core::home::pengwm_home().map(|home| home.join(SKIP_FILE_NAME))
}

/// Read the skipped release tag, if the user declined one and the file
/// survived (missing file, unreadable file: nothing skipped).
fn read_skipped_tag() -> Option<String> {
    let path = skip_file_path()?;
    match std::fs::read_to_string(&path) {
        Ok(s) => Some(s.trim().to_string()).filter(|t| !t.is_empty()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            log::debug!("skip file {}: {e}", path.display());
            None
        }
    }
}

/// Record the user's "Not now" for `tag`: `$PENGWM_HOME` is the layout
/// seam, so the verdict survives daemon restarts. Only silences this one
/// tag — a different, newer tag re-arms the ask.
pub fn write_skipped_tag(tag: &str) -> Result<(), String> {
    let path = skip_file_path().ok_or("PENGWM_HOME/HOME not resolvable")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    }
    std::fs::write(&path, format!("{tag}\n"))
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

/// The skip rule, pure so it tests without a filesystem: a declined tag
/// silences itself and nothing else.
fn is_skipped(seen: &str, skipped: &Option<String>) -> bool {
    skipped.as_deref() == Some(seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_is_per_tag() {
        assert!(is_skipped("v0.7.0", &Some("v0.7.0".to_string())));
        assert!(!is_skipped("v0.7.1", &Some("v0.7.0".to_string())));
        assert!(!is_skipped("v0.7.0", &None));
    }

    #[test]
    fn skip_file_roundtrip() {
        let _guard = crate::location::PENGWM_HOME_LOCK.lock().unwrap();
        // PENGWM_HOME is the test seam; serialized with location.rs via PENGWM_HOME_LOCK.
        let dir = std::env::temp_dir().join(format!("pengwm-skip-test-{}", std::process::id()));
        std::env::set_var("PENGWM_HOME", &dir);
        assert_eq!(read_skipped_tag(), None);
        write_skipped_tag("v0.7.0").unwrap();
        assert_eq!(read_skipped_tag(), Some("v0.7.0".to_string()));
        std::env::remove_var("PENGWM_HOME");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scheduler_gates_on_enabled_interval_and_in_flight() {
        let state: UpdateState = Arc::new(Mutex::new(None));
        let mut sched = UpdateScheduler::new(state);
        let t0 = Instant::now();

        // Disabled -> never due.
        assert!(!sched.is_due(false, t0));
        // Enabled with no prior run -> due immediately.
        assert!(sched.is_due(true, t0));

        // While in flight -> not due.
        sched.in_flight.store(true, Ordering::SeqCst);
        assert!(!sched.is_due(true, t0));
        sched.in_flight.store(false, Ordering::SeqCst);

        // Simulate check recorded at t0.
        sched.last_check = Some(t0);
        assert!(!sched.is_due(true, t0 + Duration::from_secs(60)));
        assert!(!sched.is_due(false, t0 + CHECK_INTERVAL));
        assert!(sched.is_due(true, t0 + CHECK_INTERVAL));
    }
}
