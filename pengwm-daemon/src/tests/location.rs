use super::*;

#[test]
fn exe_inside_install_root_is_installed() {
    let _guard = PENGWM_HOME_LOCK.lock().unwrap();
    // Build the candidate from the same source as the check so the test
    // stays correct whether or not the root exists on this machine.
    let bin = installed_bin_dirs()
        .into_iter()
        .next()
        .expect("PENGWM_HOME/HOME always resolvable in tests");
    let exe = bin.join("pengwm");
    assert!(path_is_installed_entry(&exe));
}

#[test]
fn lookalike_directory_is_not_installed() {
    let _guard = PENGWM_HOME_LOCK.lock().unwrap();
    // starts_with compares components, so a sibling directory whose
    // name merely shares the bin dir's name as a prefix must not pass.
    let bin = installed_bin_dirs().into_iter().next().unwrap();
    let exe = bin
        .with_file_name({
            let mut name = bin.file_name().unwrap().to_os_string();
            name.push(".bak");
            name
        })
        .join("pengwm");
    assert!(!path_is_installed_entry(&exe));
}

#[test]
fn dev_target_is_not_installed() {
    let exe = Path::new("/Users/dev/PengWM/target/debug/pengwm");
    assert!(!path_is_installed_entry(exe));
}

#[test]
fn homebrew_cellar_path_is_installed() {
    let exe = Path::new("/opt/homebrew/Cellar/pengwm/0.6.0/bin/pengwm");
    assert!(path_is_installed_entry(exe));
}

#[test]
fn other_cellar_formulas_are_not_installed() {
    // Only *pengwm's* Cellar is blessed — not Cellar/pengwm-x, not
    // some other formula's bin.
    let exe = Path::new("/opt/homebrew/Cellar/pengwm-x/0.6.0/bin/pengwm");
    assert!(!path_is_installed_entry(exe));
    let exe = Path::new("/opt/homebrew/Cellar/wget/1.21/bin/wget");
    assert!(!path_is_installed_entry(exe));
}

#[test]
fn pengwm_home_override_redirects_the_root() {
    let _guard = PENGWM_HOME_LOCK.lock().unwrap();
    // PENGWM_HOME is the test seam for the policy: it must move the
    // blessed bin dir wholesale.
    let dir = std::env::temp_dir().join(format!("pengwm-location-test-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    // The file must exist so canonicalization runs on both sides (the
    // /var -> /private/var symlink on macOS only resolves for real
    // paths).
    std::fs::write(dir.join("bin/pengwm"), b"stub").unwrap();
    std::env::set_var("PENGWM_HOME", &dir);
    assert!(path_is_installed_entry(&dir.join("bin/pengwm")));
    std::env::remove_var("PENGWM_HOME");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dev_override_defaults_off() {
    // The predicate itself is env-independent; just exercise the
    // default-off path when the variable is unset.
    std::env::remove_var("PENGWM_DEV");
    assert!(!super::dev_override_enabled());
}
