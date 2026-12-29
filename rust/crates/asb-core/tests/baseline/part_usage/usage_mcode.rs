//! `test/usage-mcode.test.mjs`, without the test of the service.

use std::fs;

use asb_core::usage::sql_mcode::{mcode_databases, read_mcode_usage};
use asb_core::usage::{Tokens, UsageRecord};
use rusqlite::Connection;
use tempfile::TempDir;

use super::{ms, tokens};

const ID: &str = "mvs_00000000000000000000000000000001";

fn now() -> i64 {
    ms("2026-12-17T12:00:00Z") as i64
}

fn insert(database: &Connection, id: i64, model: &str, ts: i64, counts: [i64; 5]) {
    let counts = counts.map(|count| count.to_string()).join(", ");
    let sql = format!(
        "insert into local_runtime_token_usage values ({id}, '{ID}', '{model}', {ts}, {counts}, 0.1, 'PRIVATE_RAW')"
    );
    database.execute_batch(&sql).unwrap();
}

fn fixture() -> (TempDir, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("v2/sqlite");
    fs::create_dir_all(&folder).unwrap();
    let database = Connection::open(folder.join("runtime-state.sqlite")).unwrap();
    database
        .execute_batch(
            "create table local_runtime_token_usage (id integer primary key, session_id text, model text, ts integer, input_tokens integer,
                output_tokens integer, reasoning_tokens integer, cache_read_tokens integer, cache_write_tokens integer, cost_usd real, raw text)",
        )
        .unwrap();
    insert(&database, 1, "synthetic/model", now() - 2000, [10, 4, 2, 20, 3]);
    insert(&database, 2, "synthetic/model", now() - 1000, [5, 1, 0, 0, 0]);
    insert(&database, 3, "synthetic/model", now() - 86_400_000, [50, 50, 0, 0, 0]);
    insert(&database, 4, "", now() - 1000, [50, 50, 0, 0, 0]);
    insert(&database, 5, "synthetic/model", now() - 1000, [0; 5]);
    (dir, database)
}

fn read(dir: &TempDir) -> Vec<UsageRecord> {
    read_mcode_usage(dir.path().to_str().unwrap(), (now() - 3000) as f64)
}

#[test]
fn mcode_usage_selects_token_fields_only_and_follows_since_ms() {
    let (dir, _database) = fixture();
    let record = |timestamp_ms: i64, tokens: Tokens| UsageRecord {
        app: "mcode",
        timestamp_ms: timestamp_ms as f64,
        model: "synthetic/model".into(),
        tokens,
        dedupe_key: None,
        session: Some(ID.into()),
    };
    assert_eq!(read(&dir), [record(now() - 2000, tokens(10, 20, 3, 6)), record(now() - 1000, tokens(5, 0, 0, 1))]);
}

#[test]
fn a_missing_mcode_database_gives_no_files_or_records() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_str().unwrap();
    assert!(mcode_databases(folder).is_empty());
    assert_eq!(read_mcode_usage(folder, 0.0), []);
}

#[test]
fn each_mcode_row_is_one_model_call_and_its_prompt_size_gives_the_tier_tag() {
    let (dir, database) = fixture();
    insert(&database, 6, "synthetic/model", now() - 500, [100_000, 10, 0, 150_000, 30_000]);
    let models: Vec<_> = read(&dir).into_iter().map(|record| record.model).collect();
    assert_eq!(models, ["synthetic/model", "synthetic/model", "synthetic/model[272k+]"]);
}
