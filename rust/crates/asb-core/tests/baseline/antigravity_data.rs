//! `test/antigravity-data.test.mjs`: the test of `windowsProcessStart`. The others go with antigravity-data.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Barrier, Mutex};

use asb_core::process::windows_process_start;
use base64::prelude::{BASE64_STANDARD, Engine as _};

use crate::support::FakeRun;

#[test]
fn windows_start_time_checks_liveness_on_each_call_and_shares_the_60_s_cache_and_pending_query() {
    // The answers belong to the process, and an agy load of another test drops the old ones.
    #[cfg(unix)]
    if crate::support::in_own_process(
        "antigravity_data::windows_start_time_checks_liveness_on_each_call_and_shares_the_60_s_cache_and_pending_query",
        &[],
    )
    .is_none()
    {
        return;
    }
    let pid = 601;
    let at = 1000;
    let live = AtomicBool::new(false);
    let answer = Mutex::new("134085888000000001\r\n");
    // The first call waits here until the second call is on its way.
    let barrier = Barrier::new(2);
    let hold = AtomicBool::new(true);
    let fake = FakeRun::new(|_| {
        if hold.swap(false, SeqCst) {
            barrier.wait();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Some((*answer.lock().unwrap()).to_owned())
    });
    let run = |program: &str, args: &[&str], options: &asb_core::process::RunOptions| fake.run(program, args, options);
    let start = |now_ms| {
        let is_alive = |value| {
            assert_eq!(value, pid);
            live.load(SeqCst)
        };
        windows_process_start(pid, is_alive, &run, now_ms)
    };
    assert_eq!(start(at), None);
    assert_eq!(fake.count(), 0);
    live.store(true, SeqCst);
    let first_ticks = Some("134085888000000001".to_owned());
    std::thread::scope(|scope| {
        let first = scope.spawn(|| start(at));
        let second = scope.spawn(|| {
            barrier.wait();
            start(at)
        });
        assert_eq!((first.join().unwrap(), second.join().unwrap()), (first_ticks.clone(), first_ticks.clone()));
    });
    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].program, "powershell.exe");
    assert_eq!(calls[0].args[..3], ["-NoProfile", "-NonInteractive", "-EncodedCommand"]);
    assert_eq!((calls[0].windows_hide, calls[0].timeout_ms, calls[0].max_buffer), (true, Some(2000), 4096));
    let bytes = BASE64_STANDARD.decode(&calls[0].args[3]).unwrap();
    let units: Vec<u16> = bytes.chunks(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
    // The complete script of the baseline.
    assert_eq!(
        String::from_utf16(&units).unwrap(),
        "$ProgressPreference='SilentlyContinue';$x = Get-CimInstance Win32_Process -Filter \"ProcessId=601\" -ErrorAction Stop\n\
         if ($x) { $x.CreationDate.ToFileTimeUtc() }"
    );
    assert_eq!(start(at + 59_999), first_ticks);
    assert_eq!(fake.count(), 1);
    *answer.lock().unwrap() = "134085888000000002\r\n";
    let next_ticks = Some("134085888000000002".to_owned());
    assert_eq!(start(at + 60_000), next_ticks);
    assert_eq!(fake.count(), 2);
    for bad in ["", "12x", " 12", "1 2", "123456789012345678901"] {
        *answer.lock().unwrap() = bad;
        let calls = fake.count();
        assert_eq!(start(at + 120_000), None, "{bad}");
        assert_eq!(fake.count(), calls + 1);
    }
    *answer.lock().unwrap() = "134085888000000002\r\n";
    let calls = fake.count();
    assert_eq!(start(at + 120_001), next_ticks);
    assert_eq!(fake.count(), calls + 1);
    live.store(false, SeqCst);
    assert_eq!(start(at + 120_002), None);
    assert_eq!(fake.count(), calls + 1);
}

/// No baseline test of its own: the rules of `readRecord` of antigravity-data.
#[cfg(unix)]
#[test]
fn a_record_is_a_small_regular_json_file_of_this_user() {
    use crate::support::at;
    use asb_core::platform::Platform::{Linux, Windows};
    use asb_core::safe_file::read_record;

    let folder = tempfile::tempdir().unwrap();
    let file = at(&folder, "a.json");
    let write = |bytes: &[u8]| std::fs::write(&file, bytes).unwrap();
    for platform in [Linux, Windows] {
        write(b"{\"a\":1}");
        assert_eq!(read_record(&file, platform).unwrap()["a"], 1);
        // Bad UTF-8 inside a text is a replacement character.
        write(b"{\"a\":\"\xff\"}");
        assert_eq!(read_record(&file, platform).unwrap()["a"], "\u{fffd}");
        write(format!("{{\"a\":1}}{}", " ".repeat(16 * 1024 - 7)).as_bytes());
        assert!(read_record(&file, platform).is_some());
        write(format!("{{\"a\":1}}{}", " ".repeat(16 * 1024 - 6)).as_bytes());
        assert_eq!(read_record(&file, platform), None);
        write(b"{\"a\":");
        assert_eq!(read_record(&file, platform), None);
        assert_eq!(read_record(folder.path(), platform), None);
        assert_eq!(read_record(at(&folder, "missing"), platform), None);
        write(b"{}");
        let link = at(&folder, "link.json");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(read_record(&link, platform), None);
        std::fs::remove_file(link).unwrap();
    }
}
