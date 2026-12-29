//! `test/session-messages.test.mjs`: the Bridge reader. In later parts: the Claude tests (1A), the Codex dashboard tests (1C; the waits of
//! "the Codex dashboard shows a Bridge approval wait ..." are here), and "session messages ..." (2A).
//!
//! The two tests of `test/codex-data.test.mjs` about the one open of a read are unit tests of `bridge_rows`.

use std::fs::{File, FileTimes};
use std::time::{Duration, UNIX_EPOCH};

use asb_core::bridge_rows::{BridgeMessage, BridgeView, invalidate_bridge_messages, read_bridge_messages};
use asb_core::js::now_ms;
use rusqlite::Connection;
use tempfile::TempDir;

use crate::support::at;

fn uuid(number: u32) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

fn state_dir() -> TempDir {
    let folder = TempDir::new().unwrap();
    std::fs::create_dir_all(at(&folder, "plugin-state/asb-bridge")).unwrap();
    folder
}

fn database_path(state_dir: &TempDir, thread_id: &str) -> String {
    at(state_dir, &format!("plugin-state/asb-bridge/{thread_id}.sqlite"))
}

/// A database with no `text` column: a reader that selects it fails.
fn bridge_database(state_dir: &TempDir, thread_id: &str, has_kind: bool) -> Connection {
    let database = Connection::open(database_path(state_dir, thread_id)).unwrap();
    let kind = if has_kind { ", kind text" } else { "" };
    let sql = format!(
        "create table messages(id integer primary key, peer_id text, direction text, status text, turn_id text,
           created_at integer, peer_address text, peer_start integer, from_mode text, expires_at integer{kind},
           drop_reason text, status_reason text, awaiting_input integer, native_input_id text, desktop_input_id text);"
    );
    database.execute_batch(&sql).unwrap();
    database
}

/// One message: sender, direction, status, time in seconds, and kind.
fn add(database: &Connection, (peer_id, direction, status, created_at, kind): (&str, &str, &str, i64, &str)) {
    let values = (peer_id, direction, status, created_at);
    let sql = "insert into messages(peer_id, direction, status, created_at) values (?, ?, ?, ?)";
    database.execute(sql, values).unwrap();
    if !kind.is_empty() {
        database.execute("update messages set kind = ? where id = last_insert_rowid()", [kind]).unwrap();
    }
}

fn set_file_time(file: &str, at_ms: i64) {
    let time = UNIX_EPOCH + Duration::from_millis(at_ms.try_into().unwrap());
    let file = File::options().write(true).open(file).unwrap();
    file.set_times(FileTimes::new().set_accessed(time).set_modified(time)).unwrap();
}

fn by_time(mut view: BridgeView) -> Vec<BridgeMessage> {
    view.messages.sort_by(|a, b| a.at_ms.total_cmp(&b.at_ms).then_with(|| a.from.cmp(&b.from)));
    view.messages
}

#[test]
fn the_bridge_reader_keeps_delivered_incoming_messages_and_never_reads_the_message_text() {
    let folder = state_dir();
    let state_dir = folder.path().to_str().unwrap();
    let now = now_ms();
    let seconds = now / 1000;
    let with_kind = bridge_database(&folder, &uuid(1), true);
    for (peer, direction, status, age, kind) in [
        (&*uuid(10), "in", "accepted", 10, "message"),
        (&uuid(11), "in", "started", 20, "message"),
        (&uuid(12), "in", "steered", 30, "message"),
        (&uuid(13), "in", "queued", 5, "message"),
        (&uuid(14), "in", "dropped", 5, "message"),
        (&uuid(15), "out", "accepted", 5, "message"),
        (&uuid(16), "in", "accepted", 5, "idle-notice"),
        (&uuid(17), "in", "accepted", 5, "subscription-expired"),
        ("not-a-uuid", "in", "accepted", 5, "message"),
        (&uuid(18), "in", "accepted", 500, "message"),
    ] {
        add(&with_kind, (peer, direction, status, seconds - age, kind));
    }
    drop(with_kind);
    add(&bridge_database(&folder, &uuid(2), false), (&uuid(20), "in", "accepted", seconds - 1, ""));
    // A database with an old file time gives no messages, though its rows are in the window.
    add(&bridge_database(&folder, &uuid(3), true), (&uuid(30), "in", "accepted", seconds - 1, "message"));
    set_file_time(&database_path(&folder, &uuid(3)), now - 600_000);
    // Files that are not a readable thread database are skipped.
    std::fs::write(database_path(&folder, &uuid(4)), "not a database").unwrap();
    std::fs::write(database_path(&folder, "notes"), "not a thread").unwrap();

    let read = |since_ms: i64| by_time(read_bridge_messages(state_dir, since_ms as f64, state_dir));
    let message =
        |to, from, age| BridgeMessage { to: uuid(to), from: uuid(from), at_ms: ((seconds - age) * 1000) as f64 };
    let wanted = [message(1, 12, 30), message(1, 11, 20), message(1, 10, 10), message(2, 20, 1)];
    assert_eq!(read(now - 120_000), wanted);
    // A later window start filters the cached rows.
    assert_eq!(read((seconds - 15) * 1000), wanted[2..]);
    assert_eq!(read_bridge_messages(&at(&folder, "missing"), 0.0, ""), BridgeView::default());
}

#[test]
fn the_bridge_reader_sees_a_row_that_an_open_wal_writer_adds() {
    let folder = state_dir();
    let state_dir = folder.path().to_str().unwrap();
    let now = now_ms();
    let seconds = now / 1000;
    let writer = bridge_database(&folder, &uuid(1), true);
    writer.query_row("pragma journal_mode=WAL", [], |_| Ok(())).unwrap();
    let senders = || -> Vec<String> {
        by_time(read_bridge_messages(state_dir, (now - 120_000) as f64, state_dir))
            .into_iter()
            .map(|message| message.from)
            .collect()
    };
    add(&writer, (&uuid(10), "in", "accepted", seconds - 2, "message"));
    assert_eq!(senders(), [uuid(10)]);
    add(&writer, (&uuid(11), "in", "accepted", seconds - 1, "message"));
    assert_eq!(senders(), [uuid(10), uuid(11)]);
}

/// No baseline test: two reads in `Promise.all` of Node.js lose no row. The databases are in WAL mode, and no program has them open.
#[test]
fn two_sources_with_one_bridge_folder_read_all_rows_at_the_same_time() {
    let folder = state_dir();
    let state_dir = folder.path().to_str().unwrap();
    let since_ms = (now_ms() - 120_000) as f64;
    for number in 1..=5 {
        let writer = bridge_database(&folder, &uuid(number), true);
        writer.query_row("pragma journal_mode=WAL", [], |_| Ok(())).unwrap();
        add(&writer, (&uuid(10), "in", "accepted", now_ms() / 1000, "message"));
    }
    let start = std::sync::Barrier::new(2);
    let read = |scope: &str| {
        start.wait();
        read_bridge_messages(state_dir, since_ms, scope).messages.len()
    };
    let short = (0..200)
        .filter(|_| {
            (1..=5).for_each(|number| invalidate_bridge_messages(Some(&database_path(&folder, &uuid(number)))));
            let counts = std::thread::scope(|threads| {
                let other = threads.spawn(|| read("made-up-scope-a"));
                (read("made-up-scope-b"), other.join().unwrap())
            });
            counts != (5, 5)
        })
        .count();
    assert_eq!(short, 0, "tries of 200 with a lost row");
}

/// RCX-290: a restore that keeps the times. On Windows, only the file ID and the change time tell the two files apart.
#[test]
fn another_file_with_the_same_size_and_time_is_read_again() {
    let folder = state_dir();
    let state_dir = folder.path().to_str().unwrap();
    let now = now_ms();
    let file = database_path(&folder, &uuid(1));
    let write = |sender| {
        add(&bridge_database(&folder, &uuid(1), true), (&uuid(sender), "in", "accepted", now / 1000 - 2, "message"));
        set_file_time(&file, now);
        std::fs::metadata(&file).unwrap().len()
    };
    let senders = || -> Vec<String> {
        let view = read_bridge_messages(state_dir, (now - 120_000) as f64, state_dir);
        view.messages.into_iter().map(|message| message.from).collect()
    };
    let size = write(10);
    assert_eq!(senders(), [uuid(10)]);
    // The old file stays, so the new one has another ID.
    std::fs::rename(&file, at(&folder, "old")).unwrap();
    assert_eq!(write(11), size);
    assert_eq!(senders(), [uuid(11)]);
}

/// Not a test of the baseline, but its result: it checks the seconds and not the milliseconds, which are `Infinity` for the first message.
#[test]
fn a_bridge_message_needs_a_finite_time_in_seconds() {
    let folder = state_dir();
    let state_dir = folder.path().to_str().unwrap();
    let now = now_ms();
    let database = bridge_database(&folder, &uuid(1), true);
    for (number, created_at) in [(10, "1e306"), (11, "1e305"), (12, "9e999"), (13, "'soon'")] {
        add(&database, (&uuid(number), "in", "accepted", 0, "message"));
        let sql = format!("update messages set created_at = {created_at} where id = last_insert_rowid()");
        database.execute(&sql, []).unwrap();
    }
    drop(database);
    let messages = by_time(read_bridge_messages(state_dir, (now - 120_000) as f64, state_dir));
    let message = |from, at_ms| BridgeMessage { to: uuid(1), from: uuid(from), at_ms };
    assert_eq!(messages, [message(11, 1e305 * 1000.0), message(10, f64::INFINITY)]);
}

/// Not a test of the baseline: a BLOB is a `Uint8Array` there, which is no text, and `Number` reads its one byte as a number.
#[cfg(target_os = "linux")]
#[test]
fn a_blob_in_a_bridge_database_is_no_text() {
    use asb_core::bridge_rows::BridgeWaits;
    use asb_core::process::process_start;

    let folder = state_dir();
    let state_dir = folder.path().to_str().unwrap();
    let now = now_ms();
    let messages = bridge_database(&folder, &uuid(1), true);
    for (number, column) in [(10, "peer_id"), (11, "status"), (12, "kind"), (13, "id")] {
        add(&messages, (&uuid(number), "in", "accepted", now / 1000, "message"));
        if column != "id" {
            let sql = format!("update messages set {column} = cast({column} as blob) where id = last_insert_rowid()");
            messages.execute(&sql, []).unwrap();
        }
    }
    let pid = std::process::id();
    let proc_start = process_start(pid).unwrap();
    for (number, value) in [(2, format!("'{proc_start}'")), (3, format!("cast('{proc_start}' as blob)"))] {
        let sql = format!(
            "create table receiver(singleton integer primary key, pid integer, proc_start text);
             create table runtime(singleton integer primary key, approvals integer, questions integer, approval_at integer,
               question_at integer);
             insert into receiver values (1, {pid}, {value});
             insert into runtime values (1, cast('2' as blob), cast('10' as blob), 7, 8);"
        );
        Connection::open(database_path(&folder, &uuid(number))).unwrap().execute_batch(&sql).unwrap();
    }
    let view = read_bridge_messages(state_dir, (now - 120_000) as f64, state_dir);
    let senders: Vec<&str> = view.messages.iter().map(|message| &*message.from).collect();
    assert_eq!(senders, [uuid(13)]);
    // The byte of `2` is 50. Two bytes are no number.
    let waits = BridgeWaits { approvals: 50, approval_at_ms: 7.0, ..BridgeWaits::default() };
    assert_eq!(view.waits.into_iter().collect::<Vec<_>>(), [(uuid(2), waits)]);
}

/// The Bridge runtime and receiver rows of a synthetic database: wait counts and times, never request text.
#[cfg(target_os = "linux")]
#[test]
fn a_bridge_approval_wait_counts_only_for_a_live_receiver() {
    use asb_core::bridge_rows::{BridgeWaits, apply_bridge_waits, invalidate_bridge_messages};
    use asb_core::process::process_start;
    use asb_core::thread::Thread;

    let folder = state_dir();
    let state_dir = folder.path().to_str().unwrap();
    let now = now_ms();
    let approval_at = now - 10 * 60_000;
    let pid = std::process::id();
    let proc_start = process_start(pid).unwrap();
    let write_waits = |thread_id: &str, proc_start: &str| {
        let database = Connection::open(database_path(&folder, thread_id)).unwrap();
        let sql = format!(
            "create table receiver(singleton integer primary key, pid integer not null, proc_start text not null);
             create table runtime(singleton integer primary key, status text not null, mode text not null,
               updated_at integer, hop_token text, approvals integer not null default 0, questions integer not null default 0,
               approval_at integer, question_at integer);
             insert into receiver values (1, {pid}, '{proc_start}');
             insert into runtime(singleton, status, mode, approvals, approval_at) values (1, 'busy', 'prompting', 1, {approval_at});"
        );
        database.execute_batch(&sql).unwrap();
    };
    write_waits(&uuid(1), &proc_start);
    // A wait is older than the message window: the old file time must not hide it.
    set_file_time(&database_path(&folder, &uuid(1)), approval_at);
    write_waits(&uuid(2), &format!("{proc_start}0"));
    // An older Bridge file: no wait columns.
    let old = "create table runtime(singleton integer primary key, status text, mode text);
               insert into runtime values (1, 'busy', 'prompting');";
    bridge_database(&folder, &uuid(3), true).execute_batch(old).unwrap();

    // The first read, a kept one, and a new one after `invalidate`.
    for _ in 0..2 {
        for _ in 0..2 {
            let view = read_bridge_messages(state_dir, (now - 120_000) as f64, state_dir);
            assert!(view.messages.is_empty());
            let waits = BridgeWaits { approvals: 1, approval_at_ms: approval_at as f64, ..BridgeWaits::default() };
            assert_eq!(view.waits.into_iter().collect::<Vec<_>>(), [(uuid(1), waits.clone())]);
            let mut thread = Thread { question_non_blocking: true, ..Thread::default() };
            apply_bridge_waits(&mut thread, &waits);
            let wanted =
                Thread { awaiting_permission: true, pending_tool_at_ms: approval_at as f64, ..Thread::default() };
            assert_eq!(thread, wanted);
        }
        invalidate_bridge_messages(Some(&database_path(&folder, &uuid(1))));
    }
}
