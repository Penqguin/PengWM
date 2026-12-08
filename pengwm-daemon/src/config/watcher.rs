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
/// any other I/O error is returned so the caller leaves state unchanged and
/// can throttle repeated warnings.
fn read_stamp(path: &Path) -> Result<Option<FileStamp>, std::io::Error> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(Some(FileStamp::from_metadata(&meta))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Stateful, zero-thread file watcher polled by the event loop.
#[derive(Debug)]
pub struct ConfigWatcher {
    path: PathBuf,
    committed: Option<FileStamp>,
    pending: Option<(Option<FileStamp>, Instant)>,
    last_poll: Instant,
    stat_error_logged: bool,
}

impl ConfigWatcher {
    /// Start watching `path` using `Instant::now()`.
    pub fn new(path: PathBuf) -> Self {
        Self::new_at(path, Instant::now())
    }

    /// Start watching `path` at an explicit `now` timestamp.
    pub fn new_at(path: PathBuf, now: Instant) -> Self {
        let mut watcher = Self {
            path,
            committed: None,
            pending: None,
            last_poll: now,
            stat_error_logged: false,
        };
        let stamp = read_stamp(&watcher.path);
        if let Some(committed) = watcher.record_stamp(stamp) {
            watcher.committed = committed;
        }
        watcher
    }

    fn record_stamp(
        &mut self,
        result: Result<Option<FileStamp>, std::io::Error>,
    ) -> Option<Option<FileStamp>> {
        match result {
            Ok(stamp) => {
                self.stat_error_logged = false;
                Some(stamp)
            }
            Err(e) => {
                if !self.stat_error_logged {
                    log::warn!("Failed to stat config file '{}': {e}", self.path.display());
                    self.stat_error_logged = true;
                }
                None
            }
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

        let stamp = read_stamp(&self.path);
        let Some(current) = self.record_stamp(stamp) else {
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
#[path = "tests/watcher.rs"]
mod tests;
