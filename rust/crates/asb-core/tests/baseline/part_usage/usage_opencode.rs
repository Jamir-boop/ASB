//! `test/usage-opencode.test.mjs`. The `sqlite3` command of ASB 1.26 has no port, so there is one way to read a database.

use std::cell::Cell;

use asb_core::usage::sql_opencode::{OPENCODE_PAGE_ROWS, open_usage_database, read_open_code_usage};
use asb_core::usage::{Tokens, UsageRecord};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{ms, tokens};

fn since() -> i64 {
    ms("2026-10-01T00:00:00Z") as i64
}

fn open(dir: &TempDir, name: &str) -> Connection {
    Connection::open(dir.path().join(name)).unwrap()
}

fn read(dir: &TempDir) -> Vec<UsageRecord> {
    read_open_code_usage(dir.path().to_str().unwrap(), since() as f64, &open_usage_database, &mut 0, &mut || {})
}

fn counts() -> Value {
    json!({ "input": 100, "output": 40, "reasoning": 10, "cache": { "read": 500, "write": 20 } })
}

fn make_database() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let database = open(&dir, "opencode.db");
    database
        .execute_batch("create table session_message (id text, type text, time_created integer, data text)")
        .unwrap();
    let row = |id: &str, row_type: &str, created: i64, data: Value| {
        let values = params![id, row_type, created, data.to_string()];
        database.execute("insert into session_message values (?, ?, ?, ?)", values).unwrap();
    };
    let created = |offset: i64| json!({ "created": since() + offset });
    let secret = "SECRET-TEXT-1234";
    row(
        "m1",
        "assistant",
        since(),
        json!({ "tokens": counts(), "model": { "modelID": "claude-test-5", "id": "wrong" }, "time": created(5000) }),
    );
    row("m2", "assistant", since() + 7_200_000, json!({ "tokens": counts(), "model": { "id": "gpt-test-1" } }));
    row(
        "m3",
        "assistant",
        since(),
        json!({ "tokens": counts(), "model": "gpt-test-2", "content": secret.repeat(200_000), "time": created(9000) }),
    );
    row(
        "old",
        "assistant",
        since() - 1000,
        json!({ "tokens": counts(), "model": "gpt-test-1", "time": created(-1000) }),
    );
    row("user", "user", since(), json!({ "tokens": counts(), "model": "gpt-test-1", "content": secret }));
    row("empty", "assistant", since(), json!({ "model": "gpt-test-1" }));
    dir
}

#[test]
fn reads_only_token_fields_of_assistant_rows() {
    let record = |offset: i64, model: &str| UsageRecord {
        app: "opencode",
        timestamp_ms: (since() + offset) as f64,
        model: model.into(),
        tokens: tokens(100, 500, 20, 50),
        dedupe_key: None,
        session: None,
    };
    let wanted = [record(5000, "claude-test-5"), record(7_200_000, "gpt-test-1"), record(9000, "gpt-test-2")];
    assert_eq!(read(&make_database()), wanted);
}

#[test]
fn both_tables_and_named_databases_count_each_id_once_in_priority_order() {
    let dir = make_database();
    let database = open(&dir, "opencode.db");
    database.execute_batch("create table message (id text, data text, time_created integer)").unwrap();
    let data = json!({ "role": "assistant", "modelID": "grok-test", "tokens": { "input": 7, "output": 2 } });
    let mut user = data.clone();
    user["role"] = "user".into();
    for (id, data) in [(Some("m1"), &data), (Some("only-message"), &data), (None, &data), (Some("user-message"), &user)]
    {
        database
            .execute("insert into message values (?, ?, ?)", params![id, data.to_string(), since() + 1000])
            .unwrap();
    }
    let beta = open(&dir, "opencode-beta.db");
    beta.execute_batch("create table message (id text, data text)").unwrap();
    let mut other = data;
    other["time"] = json!({ "created": since() + 1000 });
    for id in ["only-message", "beta"] {
        beta.execute("insert into message values (?, ?)", params![id, other.to_string()]).unwrap();
    }
    let records = read(&dir);
    assert_eq!(records.len(), 6);
    assert_eq!(records[0].model, "claude-test-5");
    assert!(records[3..].iter().all(|record| (record.model.as_str(), record.tokens.uncached) == ("grok-test", 7.0)));
}

#[test]
fn rows_use_rowid_pages_and_mid_scan_appends_wait_for_the_next_read() {
    let dir = tempfile::tempdir().unwrap();
    let writer = open(&dir, "opencode.db");
    writer.query_row("pragma journal_mode = WAL", [], |_| Ok(())).unwrap();
    writer.execute_batch("create table session_message (id text, type text, data text); begin").unwrap();
    let data = json!({ "model": "grok-test", "time": { "created": since() }, "tokens": { "input": 1 } }).to_string();
    let insert = |rowid: i64, id: String| {
        let sql = "insert into session_message (rowid, id, type, data) values (?, ?, 'assistant', ?)";
        writer.execute(sql, params![rowid, id, data]).unwrap();
    };
    for index in 0..5000 {
        insert(index - 10, format!("m{index}"));
    }
    writer.execute_batch("commit").unwrap();
    let opens = Cell::new(0);
    let counted_open = |file: &str| {
        opens.set(opens.get() + 1);
        open_usage_database(file)
    };
    let (mut pages, mut pauses) = (0, 0);
    let mut pause = || {
        pauses += 1;
        if pauses == 1 {
            insert(6000, "later".into());
        }
    };
    let records =
        read_open_code_usage(dir.path().to_str().unwrap(), since() as f64, &counted_open, &mut pages, &mut pause);
    assert_eq!(opens.get(), 1);
    assert_eq!((pages, pauses), (5000_u64.div_ceil(OPENCODE_PAGE_ROWS as u64), 5000 / OPENCODE_PAGE_ROWS));
    assert_eq!(records.len(), 5000);
    assert_eq!(records.iter().map(|record| record.tokens.uncached).sum::<f64>(), 5000.0);
    assert_eq!(read(&dir).len(), 5001);
}

/// No baseline test: ASB 1.26 reads one page for each 8 row IDs, so a row with a very large ID beside a normal one is a scan without an end.
#[test]
fn a_row_with_a_very_large_id_does_not_make_a_scan_without_an_end() {
    const MAX_ID: i64 = 9_007_199_254_740_991;
    let dir = tempfile::tempdir().unwrap();
    let database = open(&dir, "opencode.db");
    database.execute_batch("create table session_message (id text, type text, data text)").unwrap();
    for row_id in [-MAX_ID, 1, 2, 40_000_000, MAX_ID - 9, MAX_ID] {
        let tokens = json!({ "input": 1 });
        let data =
            json!({ "model": format!("m{row_id}"), "time": { "created": since() }, "tokens": tokens }).to_string();
        let sql = "insert into session_message (rowid, id, type, data) values (?, ?, 'assistant', ?)";
        database.execute(sql, params![row_id, row_id.to_string(), data]).unwrap();
    }
    let mut pages = 0;
    let folder = dir.path().to_str().unwrap();
    let records = read_open_code_usage(folder, since() as f64, &open_usage_database, &mut pages, &mut || {});
    let models: Vec<&str> = records.iter().map(|record| &*record.model).collect();
    assert_eq!(models, ["m-9007199254740991", "m1", "m2", "m40000000", "m9007199254740982", "m9007199254740991"]);
    assert!(pages < 4000, "{pages}");
}

/// No baseline test: the port goes over a gap of row IDs with no reads, and keeps the pages of ASB 1.26 (D-75). Each result is from ASB 1.26.
#[test]
fn a_gap_of_row_ids_keeps_the_records_and_the_page_borders() {
    let models_of = |row_ids: &[i64], damaged: Option<i64>, users: std::ops::Range<i64>| {
        let dir = tempfile::tempdir().unwrap();
        let database = open(&dir, "opencode.db");
        database.execute_batch("create table session_message (id text, type text, data text); begin").unwrap();
        let insert = |row_id: i64, kind: &str, data: &str| {
            let sql = "insert into session_message (rowid, id, type, data) values (?, ?, ?, ?)";
            database.execute(sql, params![row_id, format!("m{row_id}"), kind, data]).unwrap();
        };
        for row_id in row_ids {
            let tokens = json!({ "input": 1 });
            let data = json!({ "model": format!("m{row_id}"), "time": { "created": since() }, "tokens": tokens });
            insert(*row_id, "assistant", &data.to_string());
        }
        users.for_each(|row_id| insert(row_id, "user", "{}"));
        damaged.into_iter().for_each(|row_id| insert(row_id, "assistant", "{\"time\""));
        database.execute_batch("commit").unwrap();
        read(&dir).into_iter().map(|record| record.model).collect::<Vec<_>>().join(" ")
    };
    // The damaged row ends the read, and the row before it in the same page is lost with it.
    let rows = [1, 99_999, 100_000, 100_001, 100_009];
    assert_eq!(models_of(&rows, Some(100_004), 0..0), "m1 m99999 m100000");
    let rows = [-50_003, -50_002, -1, 0, 7, 30_001];
    assert_eq!(models_of(&rows, None, 0..0), "m-50003 m-50002 m-1 m0 m7 m30001");
    // Rows with no usage: 3,000 pages without a record, but with no gap.
    assert_eq!(models_of(&[-12_000, 12_001, 12_002], None, -11_999..12_001), "m-12000 m12001 m12002");
}

#[cfg(unix)]
#[test]
fn database_discovery_skips_links_and_non_files() {
    let dir = make_database();
    std::os::unix::fs::symlink(dir.path().join("opencode.db"), dir.path().join("opencode-link.db")).unwrap();
    std::fs::create_dir(dir.path().join("opencode-folder.db")).unwrap();
    assert_eq!(read(&dir).len(), 3);
}

#[test]
fn compaction_rows_with_token_counts_count_once_with_the_message_table_and_each_record_has_the_tier_of_its_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let database = open(&dir, "opencode.db");
    database
        .execute_batch(
            "create table session_message (id text, type text, time_created integer, data text);
            create table message (id text, data text, time_created integer)",
        )
        .unwrap();
    let model = json!({ "id": "claude-test-5" });
    let large =
        json!({ "tokens": { "input": 150_000, "output": 5, "cache": { "read": 60_000, "write": 0 } }, "model": model });
    let small = json!({ "tokens": { "input": 10, "output": 5 }, "model": model });
    let none = json!({ "model": model });
    for (id, row_type, data) in
        [("c1", "compaction", &large), ("c2", "compaction", &none), ("a1", "assistant", &small), ("u1", "user", &small)]
    {
        let values = params![id, row_type, since(), data.to_string()];
        database.execute("insert into session_message values (?, ?, ?, ?)", values).unwrap();
    }
    // The same compaction in the old message table counts once.
    let old = json!({ "role": "assistant", "tokens": { "input": 150_000, "output": 5 }, "modelID": "claude-test-5" });
    database.execute("insert into message values (?, ?, ?)", params!["c1", old.to_string(), since()]).unwrap();
    let rows: Vec<(String, Tokens)> = read(&dir).into_iter().map(|record| (record.model, record.tokens)).collect();
    assert_eq!(
        rows,
        [
            ("claude-test-5[200k+]".to_owned(), tokens(150_000, 60_000, 0, 5)),
            ("claude-test-5".to_owned(), tokens(10, 0, 0, 5))
        ]
    );
}
