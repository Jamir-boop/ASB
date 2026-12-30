#![cfg(target_os = "linux")]

use std::process::Command;

use asb_core::process::{PidState, pid_alive, pid_state, process_start, start};

#[test]
fn the_start_time_is_field_22_of_a_live_process_of_this_user() {
    let own = process_start(std::process::id()).unwrap();
    assert!(own.bytes().all(|byte| byte.is_ascii_digit()), "{own}");
    let mut child = start(Command::new("sleep").arg("30")).unwrap();
    let start = process_start(child.id()).unwrap();
    assert!(start.parse::<u64>().unwrap() >= own.parse::<u64>().unwrap());
    assert!(pid_alive(child.id()));
    child.kill().unwrap();
    // A zombie has no start time, but its PID still exists.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while process_start(child.id()).is_some() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(process_start(child.id()), None);
    assert!(pid_alive(child.id()));
    child.wait().unwrap();
    assert!(!pid_alive(child.id()));
    assert_eq!(process_start(child.id()), None);
    // `process.kill(pid, 0)` of Node.js: a dead process, and a live one of another user.
    assert_eq!(pid_state(child.id()), PidState::Gone);
    assert_eq!(pid_state(std::process::id()), PidState::Lives);
    assert_eq!(pid_state(0), PidState::Lives);
    assert_eq!(pid_state(1 << 31), PidState::Gone);
    if !rustix::process::getuid().is_root() {
        assert_eq!(process_start(1), None);
        assert!(!pid_alive(1));
        assert_eq!(pid_state(1), PidState::Denied);
    }
}
