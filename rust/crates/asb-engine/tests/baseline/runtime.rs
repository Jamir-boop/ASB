//! No baseline test: a program goes on when the system gives no more threads.

#![cfg(target_os = "linux")]

use std::process::Command;

/// Runs itself again in a process that can start no thread after its runtime. The user root has no such limit.
#[test]
fn a_runtime_works_when_the_system_gives_no_thread() {
    const HAS_LIMIT: &str = "ASB_NO_THREADS";
    if std::env::var(HAS_LIMIT).is_ok() {
        let runtime = asb_engine::runtime().unwrap();
        let limit = Command::new("prlimit").args(["--pid", &std::process::id().to_string(), "--nproc=1"]).status();
        if !limit.is_ok_and(|status| status.success()) {
            return eprintln!("This system has no prlimit.");
        }
        // Longer than tokio keeps its threads.
        std::thread::sleep(std::time::Duration::from_secs(11));
        for number in 0..10 {
            assert_eq!(runtime.block_on(async { tokio::task::spawn_blocking(move || number).await }).unwrap(), number);
        }
        return;
    }
    let name = "runtime::a_runtime_works_when_the_system_gives_no_thread";
    let mut command = Command::new(std::env::current_exe().unwrap());
    let output = command.args(["--exact", name]).env(HAS_LIMIT, "1").output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && text.contains("1 passed"), "{text}");
}
