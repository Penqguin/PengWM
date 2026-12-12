#![cfg(target_os = "macos")]

use pengwm_daemon::startup::{child_command, configure_allocator};
use std::process::Command;

// Exercise the real exec path in an isolated process. Never change the
// environment of the shared test runner.
#[test]
fn allocator_defaults_are_local_to_the_daemon() {
    const CASE: &str = "PENGWM_TEST_ALLOCATOR_CASE";
    const SETTING: &str = "MallocSpaceEfficient";
    const MARKER: &str = "PENGWM_MALLOC_SPACE_EFFICIENT_DEFAULT";
    if let Ok(case) = std::env::var(CASE) {
        configure_allocator();
        let injected = case == "default";
        assert_eq!(
            std::env::var(SETTING).unwrap(),
            if injected { "1" } else { &case }
        );
        let output = child_command("/usr/bin/env").output().unwrap();
        assert!(output.status.success());
        let env = String::from_utf8_lossy(&output.stdout);
        assert!(!env
            .lines()
            .any(|line| line.starts_with(&format!("{MARKER}="))));
        let prefix = format!("{SETTING}=");
        let inherited = env.lines().find_map(|line| line.strip_prefix(&prefix));
        assert_eq!(inherited, (!injected).then_some(case.as_str()));
        return;
    }
    for case in ["default", "0", "1", ""] {
        let mut test = Command::new(std::env::current_exe().unwrap());
        test.args(["--exact", "allocator_defaults_are_local_to_the_daemon"])
            .env_remove(MARKER)
            .env_remove(SETTING)
            .env(CASE, case);
        if case != "default" {
            test.env(SETTING, case);
        }
        assert!(test.status().unwrap().success(), "case {case:?}");
    }
}
