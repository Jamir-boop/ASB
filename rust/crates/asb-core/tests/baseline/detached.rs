//! No baseline test: the result of Node.js 24 and Bun 1.4.2 on Linux and Windows 10.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use asb_core::platform::Runtime;
use asb_core::process::start;
use asb_core::program;
use asb_core::resume::detach;

const TEST: &str = "detached::a_detached_program_does_not_hold_the_output_of_its_starter";

fn again(level: &str, folder: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", TEST, "--nocapture"]).env("ASB_TEST_LEVEL", level).env("ASB_TEST_FOLDER", folder);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

#[test]
#[allow(clippy::zombie_processes)] // The starter must end before the detached program does.
fn a_detached_program_does_not_hold_the_output_of_its_starter() {
    let limit = Duration::from_secs(60);
    let at = Instant::now();
    if let Ok(level) = std::env::var("ASB_TEST_LEVEL") {
        let folder = std::env::var("ASB_TEST_FOLDER").unwrap();
        let folder = Path::new(&folder);
        if level == "starter" {
            program::start(Runtime::Bun);
            let mut command = again("detached", folder);
            detach(&mut command);
            start(&mut command).unwrap();
            println!("started");
            program::exit(0);
        }
        // It lives until the test has the whole output of the starter.
        while folder.exists() && at.elapsed() < limit {
            std::thread::sleep(Duration::from_millis(50));
        }
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let mut starter = again("starter", folder.path());
    let starter = start(starter.stdout(Stdio::piped()).stderr(Stdio::piped())).unwrap();
    let output = starter.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("started"), "{output:?}");
    assert!(at.elapsed() < limit, "the detached program held the output");
}

#[cfg(target_os = "linux")]
#[test]
fn the_own_program_keeps_its_path_after_an_update() {
    const TEST: &str = "detached::the_own_program_keeps_its_path_after_an_update";
    let own = std::env::current_exe().unwrap();
    if std::env::var("ASB_TEST_LEVEL").is_ok() {
        program::start(Runtime::Bun);
        std::fs::remove_file(&own).unwrap();
        assert!(std::env::current_exe().unwrap().to_str().unwrap().ends_with(" (deleted)"));
        assert_eq!(program::own_program().unwrap(), own);
        return;
    }
    // A hard link, because the test program is large.
    let link = own.with_extension(format!("link-{}", std::process::id()));
    std::fs::hard_link(&own, &link).unwrap();
    let mut command = Command::new(&link);
    command.args(["--exact", TEST]).env("ASB_TEST_LEVEL", "own").stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = start(&mut command).unwrap().wait_with_output().unwrap();
    let _ = std::fs::remove_file(&link);
    assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"), "{output:?}");
}
