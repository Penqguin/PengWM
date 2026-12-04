//! Zero-thread config file watcher for live config reload.
//!
//! Polled from [`crate::event_loop::EventLoop::pump`] instead of spawning a
//! background `notify` thread. Captures `std::fs::metadata` stamps (following
//! symlinks) on a 500ms idle cadence and requires a 100ms settle window so
//! atomic unlink+rename saves coalesce into a single reload without flashing
//! defaults.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How often an idle watcher stats the config file.
pub const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// How long a detected change must remain unchanged before triggering a reload.
pub const SETTLE_WINDOW: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    dev: u64,
}

impl FileStamp {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
                inode: meta.ino(),
                dev: meta.dev(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            }
        }
    }
}

/// Stat `path` (following symlinks). `NotFound` maps cleanly to `Ok(None)`;
/// any other I/O error is logged and returns `Err(())` so caller state stays
/// unchanged.
fn read_stamp(path: &Path) -> Result<Option<FileStamp>, ()> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(Some(FileStamp::from_metadata(&meta))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => {
            log::warn!("Failed to stat config file '{}': {e}", path.display());
            Err(())
        }
    }
}

/// Stateful, zero-thread file watcher polled by the event loop.
#[derive(Debug)]
pub struct ConfigWatcher {
    path: PathBuf,
    committed: Option<FileStamp>,
    pending: Option<(Option<FileStamp>, Instant)>,
    last_poll: Instant,
}

impl ConfigWatcher {
    /// Start watching `path` using `Instant::now()`.
    pub fn new(path: PathBuf) -> Self {
        Self::new_at(path, Instant::now())
    }

    /// Start watching `path` at an explicit `now` timestamp.
    pub fn new_at(path: PathBuf, now: Instant) -> Self {
        let committed = read_stamp(&path).unwrap_or(None);
        Self {
            path,
            committed,
            pending: None,
            last_poll: now,
        }
    }

    /// Poll for a settled config change at `now`.
    ///
    /// Returns `true` once a creation, modification, or deletion settles for
    /// [`SETTLE_WINDOW`], committing the new state so subsequent polls stay
    /// quiet until another change occurs.
    pub fn poll(&mut self, now: Instant) -> bool {
        let min_interval = if self.pending.is_some() {
            SETTLE_WINDOW
        } else {
            POLL_INTERVAL
        };
        if now.saturating_duration_since(self.last_poll) < min_interval {
            return false;
        }
        self.last_poll = now;

        let Ok(current) = read_stamp(&self.path) else {
            return false;
        };

        match self.pending {
            None => {
                if current != self.committed {
                    self.pending = Some((current, now));
                }
                false
            }
            Some((pending_stamp, pending_since)) => {
                if current == self.committed {
                    self.pending = None;
                    false
                } else if current != pending_stamp {
                    self.pending = Some((current, now));
                    false
                } else if now.saturating_duration_since(pending_since) >= SETTLE_WINDOW {
                    self.committed = pending_stamp;
                    self.pending = None;
                    true
                } else {
                    false
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "pengwm-watcher-test-{}-{}-{}",
                label,
                std::process::id(),
                id
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn no_spurious_reload_right_after_init_for_existing_or_missing_file() {
        let dir = TempDir::new("init");
        let t0 = Instant::now();

        let existing = dir.path.join("existing.toml");
        fs::write(&existing, "gaps = 8\n").unwrap();
        let mut w_existing = ConfigWatcher::new_at(existing, t0);
        assert!(!w_existing.poll(t0));
        assert!(!w_existing.poll(t0 + POLL_INTERVAL));
        assert!(!w_existing.poll(t0 + POLL_INTERVAL + SETTLE_WINDOW));

        let missing = dir.path.join("missing/config.toml");
        let mut w_missing = ConfigWatcher::new_at(missing, t0);
        assert!(!w_missing.poll(t0));
        assert!(!w_missing.poll(t0 + POLL_INTERVAL));
        assert!(!w_missing.poll(t0 + POLL_INTERVAL + SETTLE_WINDOW));
    }

    #[test]
    fn clean_install_creates_missing_dir_and_file_then_triggers_once() {
        let dir = TempDir::new("clean-install");
        let config_dir = dir.path.join("nested").join("pengwm");
        let config_path = config_dir.join("config.toml");
        let t0 = Instant::now();

        let mut watcher = ConfigWatcher::new_at(config_path.clone(), t0);
        let t1 = t0 + POLL_INTERVAL;
        assert!(!watcher.poll(t1));

        fs::create_dir_all(&config_dir).unwrap();
        fs::write(&config_path, "outer_gap = 12\n").unwrap();

        let t2 = t1 + POLL_INTERVAL;
        assert!(!watcher.poll(t2));
        assert!(!watcher.poll(t2 + Duration::from_millis(50)));
        assert!(watcher.poll(t2 + SETTLE_WINDOW));

        // Remains quiet on subsequent polls.
        let t3 = t2 + SETTLE_WINDOW + POLL_INTERVAL;
        assert!(!watcher.poll(t3));
        assert!(!watcher.poll(t3 + SETTLE_WINDOW));
    }

    #[test]
    fn in_place_edit_settles_and_triggers_once() {
        let dir = TempDir::new("in-place");
        let config_path = dir.path.join("config.toml");
        fs::write(&config_path, "outer_gap = 8\n").unwrap();
        let t0 = Instant::now();

        let mut watcher = ConfigWatcher::new_at(config_path.clone(), t0);

        fs::write(&config_path, "outer_gap = 160\n").unwrap();
        let t1 = t0 + POLL_INTERVAL;
        assert!(!watcher.poll(t1));
        assert!(!watcher.poll(t1 + Duration::from_millis(99)));
        assert!(watcher.poll(t1 + SETTLE_WINDOW));

        let t2 = t1 + SETTLE_WINDOW + POLL_INTERVAL;
        assert!(!watcher.poll(t2));
        assert!(!watcher.poll(t2 + POLL_INTERVAL));
    }

    #[test]
    fn atomic_rename_with_transient_unlink_coalesces_without_flashing_defaults() {
        let dir = TempDir::new("atomic-rename");
        let config_path = dir.path.join("config.toml");
        let tmp_path = dir.path.join("config.toml.tmp");
        fs::write(&config_path, "outer_gap = 8\n").unwrap();
        let t0 = Instant::now();

        let mut watcher = ConfigWatcher::new_at(config_path.clone(), t0);

        // Simulate editor unlink before writing the replacement file.
        fs::remove_file(&config_path).unwrap();
        let t1 = t0 + POLL_INTERVAL;
        assert!(!watcher.poll(t1));

        // Recreate via temp file + rename within the settle window.
        fs::write(&tmp_path, "outer_gap = 2400\n").unwrap();
        fs::rename(&tmp_path, &config_path).unwrap();

        // Next poll sees the new stamp and resets the settle clock instead of
        // committing the transient None state.
        let t2 = t1 + SETTLE_WINDOW;
        assert!(!watcher.poll(t2));
        assert!(!watcher.poll(t2 + Duration::from_millis(50)));

        // Settles once for the final file.
        let t3 = t2 + SETTLE_WINDOW;
        assert!(watcher.poll(t3));

        // Quiet afterwards.
        assert!(!watcher.poll(t3 + POLL_INTERVAL));
        assert!(!watcher.poll(t3 + POLL_INTERVAL + SETTLE_WINDOW));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_config_target_edit_triggers_reload() {
        let dir = TempDir::new("symlink");
        let target = dir.path.join("target.toml");
        let link = dir.path.join("config.toml");
        fs::write(&target, "outer_gap = 8\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let t0 = Instant::now();

        let mut watcher = ConfigWatcher::new_at(link, t0);
        assert!(!watcher.poll(t0 + POLL_INTERVAL));

        fs::write(&target, "outer_gap = 3200\n").unwrap();
        let t1 = t0 + POLL_INTERVAL * 2;
        assert!(!watcher.poll(t1));
        assert!(watcher.poll(t1 + SETTLE_WINDOW));
        assert!(!watcher.poll(t1 + SETTLE_WINDOW + POLL_INTERVAL));
    }

    #[test]
    fn permanent_deletion_settles_and_triggers_reload_once() {
        let dir = TempDir::new("delete");
        let config_path = dir.path.join("config.toml");
        fs::write(&config_path, "outer_gap = 8\n").unwrap();
        let t0 = Instant::now();

        let mut watcher = ConfigWatcher::new_at(config_path.clone(), t0);

        fs::remove_file(&config_path).unwrap();
        let t1 = t0 + POLL_INTERVAL;
        assert!(!watcher.poll(t1));
        assert!(!watcher.poll(t1 + Duration::from_millis(50)));
        assert!(watcher.poll(t1 + SETTLE_WINDOW));

        // Remains quiet after deletion is committed.
        let t2 = t1 + SETTLE_WINDOW + POLL_INTERVAL;
        assert!(!watcher.poll(t2));
        assert!(!watcher.poll(t2 + SETTLE_WINDOW));
    }

    #[test]
    fn idle_polling_throttle_respects_poll_interval() {
        let dir = TempDir::new("throttle");
        let config_path = dir.path.join("config.toml");
        fs::write(&config_path, "outer_gap = 8\n").unwrap();
        let t0 = Instant::now();

        let mut watcher = ConfigWatcher::new_at(config_path.clone(), t0);
        fs::write(&config_path, "outer_gap = 128\n").unwrap();

        // Polls before POLL_INTERVAL elapses are throttled and must not detect
        // or start settling the change yet.
        assert!(!watcher.poll(t0 + Duration::from_millis(100)));
        assert!(!watcher.poll(t0 + Duration::from_millis(499)));

        // At POLL_INTERVAL, the change is observed and begins settling.
        let t1 = t0 + POLL_INTERVAL;
        assert!(!watcher.poll(t1));
        assert!(!watcher.poll(t1 + Duration::from_millis(99)));
        assert!(watcher.poll(t1 + SETTLE_WINDOW));
    }

    #[test]
    fn transient_change_reverted_before_settle_clears_pending_without_reload() {
        let dir = TempDir::new("revert");
        let config_path = dir.path.join("config.toml");
        let t0 = Instant::now();

        let mut watcher = ConfigWatcher::new_at(config_path.clone(), t0);

        // File is briefly created then removed before the settle window elapses.
        fs::write(&config_path, "outer_gap = 12\n").unwrap();
        let t1 = t0 + POLL_INTERVAL;
        assert!(!watcher.poll(t1));

        fs::remove_file(&config_path).unwrap();
        let t2 = t1 + SETTLE_WINDOW;
        assert!(!watcher.poll(t2));
        assert!(!watcher.poll(t2 + SETTLE_WINDOW));
        assert!(!watcher.poll(t2 + POLL_INTERVAL));
    }
}
