use crate::state::tests::common::setup_with_handle;

#[test]
fn reap_autostart_children_drops_exited_and_retains_running() {
    let mut sm = setup_with_handle(1).0;
    let exited = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let running = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    sm.push_autostart_child_for_test(exited);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while sm.autostart_child_count() > 0 && std::time::Instant::now() < deadline {
        sm.reap_autostart_children();
        if sm.autostart_child_count() > 0 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    assert_eq!(sm.autostart_child_count(), 0, "exited child must be reaped");

    // Running child is retained until killed.
    let running_id = running.id();
    sm.push_autostart_child_for_test(running);
    sm.reap_autostart_children();
    assert_eq!(sm.autostart_child_count(), 1);
    let _ = std::process::Command::new("kill")
        .arg(running_id.to_string())
        .status();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while sm.autostart_child_count() > 0 && std::time::Instant::now() < deadline {
        sm.reap_autostart_children();
        if sm.autostart_child_count() > 0 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    assert_eq!(sm.autostart_child_count(), 0);
}
