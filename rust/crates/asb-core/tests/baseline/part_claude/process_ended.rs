//! `test/process-ended.test.mjs`: the two tests of the live registry. The others are about the rows (2A).

use std::cell::RefCell;
use std::fs;

use asb_core::claude::registry::{ClaudeRegistry, RegistryIo};
use serde_json::json;
use tempfile::TempDir;

use crate::support::at;

#[test]
fn a_failed_read_of_an_existing_registry_file_keeps_its_last_parsed_record_a_missing_file_or_an_ended_process_drops_it()
{
    let folder = TempDir::new().unwrap();
    let file = |pid: u32| at(&folder, &format!("{pid}.json"));
    let write = |pid: u32, status: &str| {
        let record = json!({
            "pid": pid, "sessionId": "11111111-1111-4111-8111-111111111111", "name": "synthetic",
            "procStart": "133000000000000000", "entrypoint": "cli", "status": status,
        });
        fs::write(file(pid), record.to_string()).unwrap();
    };
    let alive = RefCell::new(vec![101, 102]);
    let registry = ClaudeRegistry::default();
    let read = || -> Vec<(u32, String)> {
        let is_alive = |pid| alive.borrow().contains(&pid);
        let io = RegistryIo { is_alive: &is_alive, list_pipes: &|| Ok(vec![]), ..RegistryIo::system() };
        let records = registry.read_live(&[&at(&folder, "")], true, &io).unwrap();
        records.into_iter().map(|record| (record.pid, record.status.unwrap())).collect()
    };
    let (busy, idle) = (vec![(101, "busy".to_owned())], vec![(101, "idle".to_owned())]);
    // 1. A file that is not settled yet (written just now) parses; a half-written copy then uses the last parsed record.
    write(101, "busy");
    assert_eq!(read(), busy);
    fs::write(file(101), r#"{"pid": 101, "sess"#).unwrap();
    assert_eq!(read(), busy);
    // 2. The fallback stays while the read keeps failing, and a valid write replaces it.
    assert_eq!(read(), busy);
    write(101, "idle");
    assert_eq!(read(), idle);
    // 3. A file that never parsed gives no record.
    fs::write(file(102), "not json").unwrap();
    assert_eq!(read(), idle);
    // 4. The process check runs on a fallback record: an ended process drops it.
    fs::write(file(101), "").unwrap();
    assert_eq!(read(), idle);
    alive.replace(vec![102]);
    assert_eq!(read(), []);
    // 5. A missing file drops the record.
    alive.replace(vec![101]);
    write(101, "busy");
    assert_eq!(read(), busy);
    fs::remove_file(file(101)).unwrap();
    assert_eq!(read(), []);
    fs::write(file(101), "not json").unwrap();
    assert_eq!(read(), []);
}

#[cfg(target_os = "linux")]
#[test]
fn the_linux_registry_read_keeps_a_live_record_of_this_process_through_a_failed_parse() {
    let folder = TempDir::new().unwrap();
    let pid = std::process::id();
    let start = asb_core::process::process_start(pid).unwrap();
    let registry = ClaudeRegistry::default();
    let count_after = |text: String| {
        fs::write(at(&folder, &format!("{pid}.json")), text).unwrap();
        registry.read_live(&[&at(&folder, "")], false, &RegistryIo::system()).unwrap().len()
    };
    let record =
        |start: &str| json!({ "pid": pid, "sessionId": "s", "name": "synthetic", "procStart": start }).to_string();
    assert_eq!(count_after(record(&start)), 1);
    assert_eq!(count_after("{".into()), 1);
    assert_eq!(count_after(record("1")), 0);
    // The last parsed record has the wrong start, so the process check drops it.
    assert_eq!(count_after("{".into()), 0);
}
