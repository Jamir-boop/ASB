//! Files and databases that are damaged or too large, where Node.js throws. No baseline test has these cases: the results are the ones of runs
//! of `loadCodexDashboard` and `readRolloutSignals` with the same input. The oracle has the columns with another type.

use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};

use asb_core::codex::rollout::RolloutReader;
use asb_core::codex::rows::{CodexReader, DashboardOptions};
use asb_core::js::now_ms;
use asb_core::platform::Platform;
use asb_core::reader::{FileChange, FileScan, Loaded, WatchState};
use rusqlite::Connection;
use tempfile::TempDir;

use super::support::{codex_home, load, options, read, set_file_time, thread, uuid};
use crate::support::at;

const MAX_TEXT_LENGTH: u64 = 0x1fff_ffe8;
const STARTED: &str = r#"{"timestamp":"2026-12-22T10:00:00Z","type":"event_msg","payload":{"type":"task_started"}}"#;
const UNREADABLE: &str = "ASB cannot read the Codex session logs, so Codex cards show Unknown.";

/// A home with one thread. `log` is the SQL value of its `rollout_path`, with `{dir}` for the folder.
fn home(log: &str) -> (TempDir, DashboardOptions) {
    let (folder, database) =
        codex_home("create table threads (id text, source text, title text, rollout_path, updated_at_ms integer);");
    let log = log.replace("{dir}", folder.path().to_str().unwrap());
    let sql = format!("insert into threads values ('{}', 'vscode', 'Title', {log}, 1);", uuid(1));
    database.execute_batch(&sql).unwrap();
    let options = DashboardOptions { codex_native_read_enabled: true, ..options(&folder) };
    (folder, options)
}

/// The message of the source, and `lifecycle_running` of the thread.
fn shown(loaded: &Loaded) -> (&str, Option<bool>) {
    (&loaded.provider.message, thread(loaded, &uuid(1)).lifecycle_running)
}

/// Condition C-16: the reads have the limits of Node.js, so a file with no end does not fill the memory.
#[test]
fn a_state_file_above_the_limits_of_node_fails_its_read() {
    let (folder, options) = home("null");
    let index = at(&folder, "session_index.jsonl");
    fs::write(&index, format!("{{\"id\":\"{}\",\"thread_name\":\"Index\"}}\n", uuid(1))).unwrap();
    let reader = CodexReader::default();
    assert_eq!(thread(&load(&reader, &options, now_ms()), &uuid(1)).title, "Index");
    for (size, message) in
        [(600_000_000, "Invalid string length"), (1 << 31, "File size (2147483648) is greater than 2 GiB")]
    {
        File::options().write(true).open(&index).unwrap().set_len(size).unwrap();
        let error = reader.load_dashboard(&options, &FileScan::untrusted(), now_ms()).unwrap_err();
        assert_eq!((&*error.message, error.is_missing()), (message, false));
    }
    fs::remove_file(&index).unwrap();
    // The state of the app is not necessary for the rows.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/dev/zero", at(&folder, ".codex-global-state.json")).unwrap();
        let loaded = load(&reader, &options, now_ms());
        assert_eq!((&*thread(&loaded, &uuid(1)).title, &*thread(&loaded, &uuid(1)).read_status), ("Title", "unknown"));
    }
}

#[test]
fn a_log_line_above_the_text_limit_of_node_makes_the_log_unreadable() {
    let (folder, mut options) = home("'{dir}/log.jsonl'");
    (options.initial_rollout_bytes, options.max_rollout_bytes) = (64 * 1024, 256 * 1024);
    let line = format!("{{\"type\":\"tool_output\",\"text\":\"{}\"}}\n", "x".repeat(1000));
    for (more, wanted) in [(0, ("", Some(true))), (1, (UNREADABLE, None))] {
        let mut log = File::create(at(&folder, "log.jsonl")).unwrap();
        log.write_all(format!("{STARTED}\n").as_bytes()).unwrap();
        log.seek(SeekFrom::Current((MAX_TEXT_LENGTH + more) as i64)).unwrap();
        log.write_all(format!("\n{}", line.repeat(300)).as_bytes()).unwrap();
        assert_eq!(shown(&load(&CodexReader::default(), &options, now_ms())), wanted);
    }
}

/// `Math.max(...times)` with one argument for each open question. The limit of Node.js is between 123287 and 123461, by the place of the call.
#[test]
fn a_log_with_more_open_questions_than_node_takes_arguments_is_unreadable() {
    let folder = TempDir::new().unwrap();
    let log = at(&folder, "log.jsonl");
    for (count, is_readable) in [(123_200, true), (123_500, false)] {
        let call = |id| {
            format!(
                "{{\"type\":\"function_call\",\"name\":\"request_user_input\",\"call_id\":\"{id}\",\"arguments\":\"{{\\\"questions\\\":[{{}}]}}\"}}\n"
            )
        };
        let text: String = (0..count).map(call).collect();
        let check = |max_bytes| {
            let reader = RolloutReader::default();
            // The scan state of an unreadable log stays, and the next read finds the same questions in it.
            for _ in 0..2 {
                let signals = read(&reader, &log, 64 * 1024, max_bytes);
                assert_eq!((signals.unreadable, signals.questions.awaiting_user_input), (!is_readable, is_readable));
            }
        };
        fs::write(&log, &text).unwrap();
        check(256 * 1024);
        check(1 << 30);
        fs::remove_file(&log).unwrap();
        fs::write(format!("{log}.zst"), zstd::bulk::compress(text.as_bytes(), 1).unwrap()).unwrap();
        check(256 * 1024);
    }
}

/// `Math.min(...times)` with two arguments for each message.
#[test]
fn a_load_with_more_messages_than_node_takes_arguments_fails() {
    let (folder, options) = home("null");
    fs::create_dir_all(at(&folder, "plugin-state/asb-bridge")).unwrap();
    let bridge = Connection::open(at(&folder, &format!("plugin-state/asb-bridge/{}.sqlite", uuid(1)))).unwrap();
    bridge
        .execute_batch("create table messages(peer_id text, direction text, status text, created_at integer);")
        .unwrap();
    let now = now_ms();
    let load_with = |count: usize| {
        let sql = "with recursive n(i) as (select 1 union all select i + 1 from n where i < ?)
            insert into messages select ?, 'in', 'accepted', ? from n;";
        bridge.execute("delete from messages;", []).unwrap();
        bridge.execute(sql, (count as i64, uuid(2), now / 1000 + 60)).unwrap();
        CodexReader::default().load_dashboard(&options, &FileScan::untrusted(), now)
    };
    assert_eq!(thread(&load_with(61_600).unwrap(), &uuid(1)).incoming_messages.len(), 61_600);
    assert_eq!(load_with(61_800).unwrap_err().message, "Maximum call stack size exceeded");
}

/// Node.js takes the bytes of a BLOB as a path, but the check of a trusted scan and the name of a compressed log need a text.
#[test]
fn a_log_path_that_is_a_blob_is_read_only_without_a_kept_result() {
    let (folder, options) = home("cast('{dir}/log.jsonl' as blob)");
    let log = at(&folder, "log.jsonl");
    fs::write(&log, format!("{STARTED}\n")).unwrap();
    fs::write(at(&folder, "session_index.jsonl"), "").unwrap();
    fs::write(at(&folder, ".codex-global-state.json"), "{}").unwrap();
    set_file_time(at(&folder, "state_5.sqlite"), now_ms() - 60_000);
    let reader = CodexReader::default();
    let trusted = |changes: &[&str]| {
        let changes = changes.iter().map(|name| FileChange { file_path: at(&folder, name), index: false }).collect();
        let directories = vec![folder.path().to_str().unwrap().to_owned()];
        FileScan::trusted(WatchState { changes, directories, ..WatchState::default() }, Platform::CURRENT)
    };
    let load = |scan: FileScan| reader.load_dashboard(&options, &scan, now_ms());
    let first = load(FileScan::untrusted()).unwrap();
    assert_eq!(shown(&first), ("", Some(true)));
    // A row with such a path has no chat.
    assert_eq!(thread(&first, &uuid(1)).rollout_path, "");
    assert_eq!(load(trusted(&[])).unwrap_err().message, "filePath.startsWith is not a function");
    assert_eq!(shown(&load(trusted(&["other"])).unwrap()), (UNREADABLE, None));
    assert_eq!(shown(&load(trusted(&[])).unwrap()), (UNREADABLE, None));
    assert_eq!(shown(&load(FileScan::untrusted()).unwrap()), ("", Some(true)));
    fs::write(format!("{log}.zst"), zstd::bulk::compress(STARTED.as_bytes(), 1).unwrap()).unwrap();
    fs::remove_file(&log).unwrap();
    assert_eq!(shown(&load(FileScan::untrusted()).unwrap()), (UNREADABLE, None));
}

/// A path that is no UTF-8 is lost in a text column, but a BLOB has its bytes.
#[cfg(target_os = "linux")]
#[test]
fn a_log_path_that_is_a_blob_can_have_any_bytes() {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::OsStr::from_bytes(b"log-\xff.jsonl");
    let (folder, options) = home("cast('{dir}/log-' as blob) || x'ff' || cast('.jsonl' as blob)");
    let database = Connection::open(at(&folder, "state_5.sqlite")).unwrap();
    database.execute("update threads set rollout_path = cast(rollout_path as blob);", []).unwrap();
    fs::write(folder.path().join(name), STARTED).unwrap();
    assert_eq!(shown(&load(&CodexReader::default(), &options, now_ms())), ("", Some(true)));
}

/// Entry D-35: a title that is no text shows the text form of its value. The baseline does not read a column `thread_name` of the database.
#[test]
fn a_title_that_is_no_text_is_shown_as_text() {
    for column in ["name", "title"] {
        for (value, wanted) in
            [("x'5468'", "84,104"), ("x'54'", "84"), ("7", "7"), ("1.5", "1.5"), ("null", ""), ("'Text'", "Text")]
        {
            let (folder, database) =
                codex_home("create table threads (id text, source text, name, title, updated_at_ms integer);");
            let sql = format!(
                "insert into threads (id, source, {column}, updated_at_ms) values ('{}', 'vscode', {value}, 2);
                 insert into threads values ('{}', 'vscode', null, 'Other', 1);",
                uuid(1),
                uuid(2)
            );
            database.execute_batch(&sql).unwrap();
            let loaded = load(&CodexReader::default(), &options(&folder), now_ms());
            let titles = [uuid(1), uuid(2)].map(|id| thread(&loaded, &id).title.to_string());
            assert_eq!(titles, [wanted, "Other"], "{column} = {value}");
        }
    }
}
