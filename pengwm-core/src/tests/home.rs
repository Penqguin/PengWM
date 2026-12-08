use super::*;

#[test]
fn override_moves_the_root() {
    // PENGWM_HOME is the test seam: it must move the root wholesale.
    // The only test in this crate that touches the variable.
    let dir = std::env::temp_dir().join(format!("pengwm-home-test-{}", std::process::id()));
    std::env::set_var("PENGWM_HOME", &dir);
    assert_eq!(pengwm_home(), Some(dir.clone()));
    std::env::remove_var("PENGWM_HOME");
    assert_eq!(
        pengwm_home(),
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".pengwm"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}
