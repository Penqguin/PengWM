//! Scope allocator tuning to the daemon, including manual launches and
//! existing LaunchAgents. Explicit settings belong to the caller.
use std::ffi::OsStr;
use std::process::Command;

const SETTING: &str = "MallocSpaceEfficient";
const INJECTED: &str = "PENGWM_MALLOC_SPACE_EFFICIENT_DEFAULT";

/// libmalloc reads its settings before main. Replace the process once, keeping
/// its PID and launchd supervision. Failure to optimize must not block startup.
#[cfg(target_os = "macos")]
pub fn configure_allocator() {
    use std::os::unix::process::CommandExt;

    if std::env::var_os(SETTING).is_some() || std::env::var_os(INJECTED).is_some() {
        return;
    }
    let err = match std::env::current_exe() {
        Ok(exe) => Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env(SETTING, "1")
            .env(INJECTED, "1")
            .exec(),
        Err(err) => err,
    };
    eprintln!("Could not enable space-efficient allocation: {err}");
}

pub fn child_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    if std::env::var_os(INJECTED).as_deref() == Some(OsStr::new("1")) {
        command.env_remove(SETTING).env_remove(INJECTED);
    }
    command
}
