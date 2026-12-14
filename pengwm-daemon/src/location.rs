//! One-copy policy: the daemon must run from `$PENGWM_HOME/bin` (default
//! `~/.pengwm/bin`) or Homebrew Cellar unless `PENGWM_DEV=1` is set.
//! Refusals exit 0 so launchd's `KeepAlive` (`SuccessfulExit=false`) does not
//! respawn a refused copy.

use std::path::{Path, PathBuf};

pub use pengwm_core::home::pengwm_home;

/// The installed-binary directory the one-copy policy accepts.
pub fn installed_bin_dir() -> Option<PathBuf> {
    pengwm_home().map(|home| home.join("bin"))
}

/// True when `path` lives in the installed bin directory or in a Homebrew
/// Cellar pengwm path (`.../Cellar/pengwm/<version>/...`).
pub fn path_is_installed_entry(path: &Path) -> bool {
    // Canonicalize so symlinks on either side (e.g. a $PREFIX symlink into
    // the bin dir, or brew's Cellar symlinks) still match; fall back to the
    // literal path when the root is not on disk yet.
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if let Some(bin) = installed_bin_dir() {
        let bin = bin.canonicalize().unwrap_or(bin);
        if resolved.starts_with(&bin) {
            return true;
        }
    }
    // Homebrew installs live in `.../Cellar/pengwm/<version>/bin/...` and
    // move with every upgrade; bless the Cellar path shape so brew users
    // satisfy the policy too. Component-wise so only *pengwm's* Cellar
    // matches (not "Cellar/pengwm-x" neighbors).
    let mut components = resolved.components();
    while let Some(comp) = components.next() {
        if comp.as_os_str() == "Cellar"
            && components.next().map(|c| c.as_os_str() == "pengwm") == Some(true)
        {
            return true;
        }
    }
    false
}

/// `PENGWM_DEV=1` (any non-empty value except "0") opts dev builds back in.
pub fn dev_override_enabled() -> bool {
    match std::env::var("PENGWM_DEV") {
        Ok(value) => !value.is_empty() && value != "0",
        Err(_) => false,
    }
}

/// Refuse (exit 0) unless this is a development build or the running binary
/// sits in the installed bin dir. `action` names the operation being
/// refused ("start", "update"), `guidance` is the one-line advice printed
/// after the offending path.
fn ensure_installed_location(action: &str, guidance: &str) {
    if dev_override_enabled() {
        return;
    }
    match std::env::current_exe().and_then(|p| p.canonicalize()).ok() {
        Some(exe) if path_is_installed_entry(&exe) => {}
        exe => {
            let exe = exe.unwrap_or_else(|| PathBuf::from("<unknown>"));
            let root = pengwm_home()
                .map(|h| h.join("bin").display().to_string())
                .unwrap_or_else(|| "~/.pengwm/bin".to_string());
            eprintln!("error: refusing to {action}: this looks like a non-installed PengWM copy");
            eprintln!("  at: {}", exe.display());
            eprintln!("{guidance}");
            eprintln!("The installed copy lives in {root} — start that one.");
            eprintln!("If this is a development build, set PENGWM_DEV=1 to allow it.");
            // Exit 0: KeepAlive restarts only on nonzero exits, so an
            // intentionally refused daemon must not look like a crash.
            std::process::exit(0);
        }
    }
}

/// Called by the daemon start path, right after the single-instance guard.
pub fn enforce_installed_location() {
    ensure_installed_location("start", "Run install.sh to install PengWM properly.");
}

/// Called by `pengwm update`: it modifies the installed copy, so a dev
/// checkout must not run the installer on its behalf.
pub fn enforce_installed_for_update() {
    ensure_installed_location(
        "update",
        "updates apply to the installed copy — install first.",
    );
}

#[cfg(test)]
pub(crate) static PENGWM_HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
#[path = "tests/location.rs"]
mod tests;
