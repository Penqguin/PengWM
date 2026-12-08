use super::*;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn reap_exited_drops_finished_and_retains_running_until_exit() {
    let mut reaper = ChildReaper::new();
    assert!(reaper.is_empty());

    let exited = Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
    let running = Command::new("sleep").arg("30").spawn().unwrap();
    let running_pid = running.id();

    reaper.track_many([exited, running]);
    assert_eq!(reaper.len(), 2);

    let deadline = Instant::now() + Duration::from_secs(3);
    while reaper.len() > 1 && Instant::now() < deadline {
        reaper.reap_exited();
        if reaper.len() > 1 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(
        reaper.len(),
        1,
        "exited child must be reaped while running child stays tracked"
    );

    assert_eq!(reaper.reap_exited(), 0);
    assert_eq!(reaper.len(), 1);

    let _ = Command::new("kill").arg(running_pid.to_string()).status();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut total_reaped = 0;
    while !reaper.is_empty() && Instant::now() < deadline {
        total_reaped += reaper.reap_exited();
        if !reaper.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(total_reaped, 1);
    assert!(reaper.is_empty());
}
