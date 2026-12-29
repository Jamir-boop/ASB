//! `test/session-messages.test.mjs`: the Codex dashboard tests, without the board rows of part 2A.

use std::fs;

use asb_core::codex::rows::CodexReader;
use asb_core::js::now_ms;
use asb_core::reader::{ReaderSource, SourceReader};
use asb_core::thread::IncomingMessage;
use rusqlite::Connection;
use tempfile::TempDir;

use super::support::{THREADS_SCHEMA, codex_home, load, options, thread, trusted, uuid};
use crate::support::at;

fn home() -> TempDir {
    let (folder, database) = codex_home(THREADS_SCHEMA);
    fs::create_dir_all(at(&folder, "plugin-state/asb-bridge")).unwrap();
    for number in 1..=3 {
        database
            .execute("insert into threads (id, title, updated_at_ms) values (?, 'Title', ?)", (uuid(number), now_ms()))
            .unwrap();
    }
    folder
}

fn bridge(folder: &TempDir, number: usize, sql: &str) {
    let path = at(folder, &format!("plugin-state/asb-bridge/{}.sqlite", uuid(number)));
    Connection::open(path).unwrap().execute_batch(sql).unwrap();
}

fn message(folder: &TempDir, number: usize, from: usize, at_seconds: i64) {
    let from = uuid(from);
    let sql = format!(
        "create table messages(peer_id text, direction text, status text, kind text, created_at integer);
         insert into messages values ('{from}', 'in', 'accepted', 'message', {at_seconds});"
    );
    bridge(folder, number, &sql);
}

#[test]
fn the_codex_dashboard_attaches_incoming_bridge_messages_to_the_receiving_thread() {
    let folder = home();
    let now = now_ms();
    let seconds = now / 1000 - 3;
    message(&folder, 1, 2, seconds);
    let loaded = load(&CodexReader::default(), &options(&folder), now);
    let wanted = [IncomingMessage { from: uuid(2), at_ms: (seconds * 1000) as f64 }];
    assert_eq!(thread(&loaded, &uuid(1)).incoming_messages, wanted);
    assert!(thread(&loaded, &uuid(2)).incoming_messages.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn the_codex_dashboard_shows_a_bridge_approval_wait_only_for_a_live_receiver() {
    let folder = home();
    let now = now_ms();
    let approval_at = now - 10 * 60_000;
    let pid = std::process::id();
    let proc_start = asb_core::process::process_start(pid).unwrap();
    for (number, proc_start) in [(1, proc_start.clone()), (2, format!("{proc_start}0"))] {
        let sql = format!(
            "create table receiver(singleton integer, pid integer, proc_start text);
             create table runtime(singleton integer, approvals integer, questions integer, approval_at integer, question_at integer);
             insert into receiver values (1, {pid}, '{proc_start}');
             insert into runtime values (1, 1, 0, {approval_at}, null);"
        );
        bridge(&folder, number, &sql);
    }
    bridge(&folder, 3, "create table runtime(singleton integer, status text);");
    let loaded = load(&CodexReader::default(), &options(&folder), now);
    let live = thread(&loaded, &uuid(1));
    assert!(live.awaiting_permission && !live.awaiting_user_input);
    assert_eq!(live.pending_tool_at_ms, approval_at as f64);
    for number in [2, 3] {
        let other = thread(&loaded, &uuid(number));
        assert!(!other.awaiting_permission);
        assert_eq!(other.pending_tool_at_ms, 0.0);
    }
}

/// RCX-298: a Mac has no `/proc`, so the wait of a live receiver does not show. Its start time is right here, as ASB Bridge writes it.
#[cfg(target_os = "macos")]
#[test]
fn on_a_mac_the_codex_dashboard_shows_no_bridge_wait() {
    let folder = home();
    let now = now_ms();
    let pid = std::process::id();
    assert_eq!(asb_core::process::process_start(pid), None);
    let mut ps = std::process::Command::new("ps");
    ps.args(["-o", "lstart=", "-p", &pid.to_string()]).env("LC_ALL", "C").env("TZ", "UTC");
    let output = String::from_utf8(ps.output().unwrap().stdout).unwrap();
    let start = output.trim();
    assert!(!start.is_empty());
    let sql = format!(
        "create table receiver(singleton integer, pid integer, proc_start text);
         create table runtime(singleton integer, approvals integer, questions integer, approval_at integer, question_at integer);
         insert into receiver values (1, {pid}, '{start}');
         insert into runtime values (1, 1, 1, {now}, {now});"
    );
    bridge(&folder, 1, &sql);
    let loaded = load(&CodexReader::default(), &options(&folder), now);
    let live = thread(&loaded, &uuid(1));
    assert!(!live.awaiting_permission && !live.awaiting_user_input);
}

/// RCX-309 to RCX-313 and RCX-370: when the last load of a source is used again.
#[test]
fn a_trusted_scan_uses_the_last_load_again_until_a_message_comes_or_goes() {
    let folder = home();
    let data_dir = folder.path().to_str().unwrap().to_owned();
    let now = now_ms();
    let seconds = now / 1000 - 60;
    message(&folder, 1, 2, seconds);
    let source = ReaderSource { cache_scope: data_dir.clone(), data_dir: data_dir.clone(), ..ReaderSource::default() };
    let reader = CodexReader::default();
    let first_thread = |at_ms| {
        let loaded = reader.load(&source, &trusted(&data_dir), at_ms).unwrap();
        loaded.threads.iter().find(|thread| thread.id == uuid(1)).unwrap().clone()
    };
    let same = |a: i64, b: i64| std::sync::Arc::ptr_eq(&first_thread(a), &first_thread(b));
    let database = at(&folder, "state_5.sqlite");
    super::support::set_file_time(&database, now - 5000);
    // With no session index or app state, each load is new.
    assert!(!same(now, now));
    fs::write(at(&folder, "session_index.jsonl"), "").unwrap();
    assert!(!same(now, now));
    fs::write(at(&folder, ".codex-global-state.json"), "{}").unwrap();
    assert!(same(now, now));
    // The message goes out of its window 120001 ms after its time, and a load is not used for an earlier time.
    let end = seconds * 1000 + 120_001;
    assert!(same(now, end - 1));
    assert!(!same(now, end));
    assert!(!same(now, now - 1));
    // A database that changed in the last second gives new rows.
    first_thread(now);
    super::support::set_file_time(&database, now_ms() + 30_000);
    assert!(!same(now, now));
    // An event for the folder, and a removed source.
    super::support::set_file_time(&database, now - 5000);
    let kept = first_thread(now);
    let untrusted = reader.load(&source, &asb_core::reader::FileScan::untrusted(), now).unwrap();
    assert!(!untrusted.threads.iter().any(|thread| std::sync::Arc::ptr_eq(thread, &kept)));
    let kept = first_thread(now);
    reader.retain_sources(&[]);
    reader.retain_sources(std::slice::from_ref(&source));
    assert!(!std::sync::Arc::ptr_eq(&kept, &first_thread(now)));
}

/// `loaderCache` of `src/switchboard.mjs`: a source keeps its load by its ID, also while it is off, until one of its settings changes.
#[test]
fn a_codex_source_keeps_its_load_until_it_is_away_or_has_another_setting() {
    let folder = home();
    let data_dir = folder.path().to_str().unwrap().to_owned();
    let now = now_ms();
    super::support::set_file_time(at(&folder, "state_5.sqlite"), now - 5000);
    fs::write(at(&folder, "session_index.jsonl"), "").unwrap();
    fs::write(at(&folder, ".codex-global-state.json"), "{}").unwrap();
    let reader = CodexReader::default();
    let load = |id: &str, settings: &str| {
        let source = ReaderSource {
            id: id.into(),
            settings: settings.into(),
            cache_scope: data_dir.clone(),
            data_dir: data_dir.clone(),
            ..ReaderSource::default()
        };
        reader.load(&source, &trusted(&data_dir), now).unwrap().threads[0].clone()
    };
    let same = std::sync::Arc::ptr_eq;
    let first = load("codex", "plain");
    assert!(same(&first, &load("codex", "plain")));
    assert!(!same(&first, &load("other", "plain")));
    reader.retain_kept_loads(&["codex".into()]);
    assert!(same(&first, &load("codex", "plain")));
    let second = load("codex", "color");
    assert!(!same(&first, &second) && same(&second, &load("codex", "color")));
    assert!(!same(&first, &load("codex", "plain")));
    let third = load("codex", "plain");
    reader.retain_kept_loads(&["other".into()]);
    assert!(!same(&third, &load("codex", "plain")));
    // The path of the database has the same rule: a trusted scan sees a newer database only after a change of the settings.
    fs::copy(at(&folder, "state_5.sqlite"), at(&folder, "state_6.sqlite")).unwrap();
    Connection::open(at(&folder, "state_6.sqlite")).unwrap().execute("update threads set title = 'Newer'", ()).unwrap();
    assert_eq!(load("codex", "plain").title, "Title");
    assert_eq!(load("codex", "color").title, "Newer");
}

/// A receiver ends with no file change. A reported log of another Codex home ends the kept load of its home before the check after 5 s.
#[cfg(target_os = "linux")]
#[test]
fn a_changed_log_of_another_home_ends_the_wait_of_a_receiver_that_is_gone() {
    // The other home is loaded before the one of the receiver, or after it.
    for (other, waiting) in [(0, 1), (1, 0)] {
        check_receiver_that_is_gone(other, waiting);
    }
}

#[cfg(target_os = "linux")]
fn check_receiver_that_is_gone(other: usize, waiting: usize) {
    use asb_core::reader::{FileChange, FileScan, WatchState};
    let now = now_ms();
    let homes = [home(), home()];
    let dirs = homes.each_ref().map(|home| home.path().to_str().unwrap().to_owned());
    for home in &homes {
        let log = at(home, "log.jsonl");
        fs::write(&log, "").unwrap();
        let database = Connection::open(at(home, "state_5.sqlite")).unwrap();
        database.execute("update threads set rollout_path = ? where id = ?", (&log, uuid(1))).unwrap();
        drop(database);
        super::support::set_file_time(at(home, "state_5.sqlite"), now - 60_000);
        fs::write(at(home, "session_index.jsonl"), "").unwrap();
        fs::write(at(home, ".codex-global-state.json"), "{}").unwrap();
    }
    let mut receiver = asb_core::process::start(std::process::Command::new("sleep").arg("30")).unwrap();
    let pid = receiver.id();
    let proc_start = asb_core::process::process_start(pid).unwrap();
    let sql = format!(
        "create table receiver(singleton integer, pid integer, proc_start text);
         create table runtime(singleton integer, approvals integer, questions integer, approval_at integer, question_at integer);
         insert into receiver values (1, {pid}, '{proc_start}');
         insert into runtime values (1, 1, 0, {now}, null);"
    );
    bridge(&homes[waiting], 1, &sql);
    let reader = CodexReader::default();
    let is_waiting = |at_ms, changes: &[String]| {
        let changes = changes.iter().map(|path| FileChange { file_path: path.clone(), index: false }).collect();
        let state = WatchState { changes, directories: dirs.to_vec(), ..WatchState::default() };
        let scan = FileScan::trusted(state, asb_core::platform::Platform::CURRENT);
        let load = |dir: &String| {
            let source = ReaderSource {
                id: dir.clone(),
                cache_scope: dir.clone(),
                data_dir: dir.clone(),
                ..ReaderSource::default()
            };
            reader.load(&source, &scan, at_ms).unwrap()
        };
        let loaded = dirs.each_ref().map(load);
        thread(&loaded[waiting], &uuid(1)).awaiting_permission
    };
    assert!(is_waiting(now, &[]));
    receiver.kill().unwrap();
    receiver.wait().unwrap();
    assert!(is_waiting(now + 1000, &[]));
    assert!(!is_waiting(now + 2000, &[at(&homes[other], "log.jsonl")]));
}
