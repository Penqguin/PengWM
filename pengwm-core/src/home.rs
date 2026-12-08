//! The install root — where PengWM lives on disk. Every crate resolves it
//! the same way: `$PENGWM_HOME` when set (the test seam and the
//! `install.sh --home` override), else `$HOME/.pengwm`. The daemon's
//! one-copy policy blesses `<root>/bin`; the menubar drops its small
//! verdict files beside it (e.g. `skip-update`).

use std::path::PathBuf;

/// The install root: `$PENGWM_HOME` (default `~/.pengwm`). The blessed
/// binary directory is `<root>/bin`; the CLI symlinks, LaunchAgent, and
/// the daemon's one-copy policy all resolve against it.
pub fn pengwm_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("PENGWM_HOME") {
        if !home.is_empty() {
            return Some(PathBuf::from(home));
        }
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".pengwm"))
}

#[cfg(test)]
#[path = "tests/home.rs"]
mod tests;
