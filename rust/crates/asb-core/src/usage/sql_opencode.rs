//! Usage of the OpenCode databases (port of `src/usage-opencode.mjs`).
//!
//! Ported in part from T3 Code (<https://github.com/pingdotgg/t3code>), packages/provider-opencode/src/server/usage.ts, commit 3cb16cf. MIT
//! License, Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.
//! JSON functions select token counts, model, and time, never the whole message data.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use rusqlite::Connection;
use serde_json::Value;

use super::pricing::tier_model;
use super::{Tokens, UsageRecord};
use crate::folder::read_dir_sorted;
use crate::js;
use crate::path;
use crate::runtime_text::uninterrupted;
use crate::sqlite::{Row, SqliteDatabase, open_read_only, read_rows};

pub const OPENCODE_PAGE_ROWS: i64 = 8;
/// After this number of pages with no row, the read goes on at the next row ID that exists.
const MAX_EMPTY_PAGES: u32 = 1000;

/// `Number(value)` of a column without its fraction, else 0.
pub(super) fn column_count(row: &Row, name: &str) -> f64 {
    let value = column_number(row, name);
    if value.is_finite() && value > 0.0 { value.trunc() } else { 0.0 }
}

pub(super) fn column_number(row: &Row, name: &str) -> f64 {
    row.get(name).map_or(f64::NAN, js::number_of)
}

/// The record of a row of OpenCode or mcode: one model call. `None` for a row with no usage at or after `since_ms`.
pub(super) fn usage_record(app: &'static str, row: &Row, since_ms: f64) -> Option<UsageRecord> {
    let text = |name: &str| row.get(name).and_then(Value::as_str).filter(|text| !text.is_empty());
    let timestamp_ms = column_number(row, "at");
    let model = text("model").filter(|_| timestamp_ms.is_finite() && timestamp_ms >= since_ms)?;
    let tokens = Tokens {
        uncached: column_count(row, "input"),
        cache_read: column_count(row, "cache_read"),
        cache_write: column_count(row, "cache_write"),
        output: column_count(row, "output") + column_count(row, "reasoning"),
    };
    tokens.any().then(|| UsageRecord {
        app,
        timestamp_ms,
        model: tier_model(model, tokens.prompt(), false),
        tokens,
        dedupe_key: None,
        session: text("session").map(str::to_owned),
    })
}

/// The databases of a data folder: `opencode.db` first, then the others by name.
pub fn open_code_databases(data_dir: &str) -> Vec<String> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^opencode(?:-[a-zA-Z0-9_-]+)?\.db$").expect("a valid pattern"));
    let mut names = read_dir_sorted(data_dir).unwrap_or_default();
    names.retain(|name| NAME.is_match(name));
    names.sort_by(|a, b| match (a == "opencode.db", b == "opencode.db") {
        (true, _) => Ordering::Less,
        (_, true) => Ordering::Greater,
        _ => a.cmp(b),
    });
    let is_file = |file: &String| uninterrupted(|| fs::symlink_metadata(file)).is_ok_and(|info| info.is_file());
    names.iter().map(|name| path::join(&[data_dir, name])).filter(is_file).collect()
}

fn usage_sql(since_ms: f64, table: &str, has_time_created: bool, has_session_id: bool) -> String {
    let at = if has_time_created {
        "coalesce(json_extract(data, '$.time.created'), time_created)"
    } else {
        "json_extract(data, '$.time.created')"
    };
    // A compaction row is the model call of a summary; its token counts have the same fields.
    let role = if table == "session_message" {
        "type in ('assistant', 'compaction')"
    } else {
        "json_extract(data, '$.role') = 'assistant'"
    };
    let session = if has_session_id {
        "coalesce(session_id, json_extract(data, '$.sessionID'))"
    } else {
        "json_extract(data, '$.sessionID')"
    };
    let since = js::number_text(since_ms.trunc());
    format!(
        "select id, json_extract(data, '$.tokens.input') as input, json_extract(data, '$.tokens.output') as output,
    json_extract(data, '$.tokens.reasoning') as reasoning, json_extract(data, '$.tokens.cache.read') as cache_read,
    json_extract(data, '$.tokens.cache.write') as cache_write,
    coalesce(json_extract(data, '$.model.modelID'), json_extract(data, '$.model.id'), json_extract(data, '$.modelID'),
      case when json_type(data, '$.model') = 'text' then json_extract(data, '$.model') end) as model,
    {session} as session,
    {at} as at
    from {table} where {role} and json_type(data, '$.tokens') = 'object' and {at} >= {since} and rowid > ? and rowid <= ? order by rowid;"
    )
}

/// How `read_open_code_usage` opens a database; tests give another one.
pub type OpenDatabase<'a> = &'a dyn Fn(&str) -> rusqlite::Result<SqliteDatabase>;

pub fn open_usage_database(file: &str) -> rusqlite::Result<SqliteDatabase> {
    open_read_only(file, Duration::from_millis(100))
}

/// The usage of all databases of a data folder. `pages` counts the pages, and `pause` runs after each one.
pub fn read_open_code_usage(
    data_dir: &str,
    since_ms: f64,
    open: OpenDatabase,
    pages: &mut u64,
    pause: &mut dyn FnMut(),
) -> Vec<UsageRecord> {
    let mut records = Vec::new();
    let mut seen = HashSet::new();
    for file in open_code_databases(data_dir) {
        let mut append = |rows: Vec<Row>| {
            for row in rows {
                let Some(record) = usage_record("opencode", &row, since_ms) else { continue };
                // A missing ID and an empty one name no row, and two BLOBs are never the same value in JavaScript.
                let is_id = |id: &&Value| !id.is_null() && !id.is_array() && *id != "";
                if row.get("id").filter(is_id).is_none_or(|id| seen.insert(id.to_string())) {
                    records.push(record);
                }
            }
        };
        // An unreadable database does not hide the other databases. The records before the error stay.
        let _ = open(&file).and_then(|database| read_database(&database, since_ms, &mut append, pages, pause));
    }
    records
}

fn read_database(
    database: &Connection,
    since_ms: f64,
    append: &mut dyn FnMut(Vec<Row>),
    pages: &mut u64,
    pause: &mut dyn FnMut(),
) -> rusqlite::Result<()> {
    for table in ["session_message", "message"] {
        let columns = read_rows(database, &format!("PRAGMA table_info({table})"), [])?;
        let has_column = |name: &str| columns.iter().any(|column| column.get("name").is_some_and(|text| text == name));
        if columns.is_empty() {
            continue;
        }
        let sql = usage_sql(since_ms, table, has_column("time_created"), has_column("session_id"));
        let range = read_rows(database, &format!("select min(rowid) as first, max(rowid) as last from {table}"), [])?;
        let edge = |rows: &[Row], name: &str| rows.first()?.get(name)?.as_i64();
        let (Some(first), Some(last)) = (edge(&range, "first"), edge(&range, "last")) else { continue };
        let next_sql = format!("select min(rowid) as next from {table} where rowid > ? and rowid <= ?");
        let mut after = first - 1;
        let mut empty_pages = 0;
        while after < last {
            let end = after + OPENCODE_PAGE_ROWS;
            let rows = read_rows(database, &sql, [after, last.min(end)].map(|row_id| row_id as f64))?;
            empty_pages = if rows.is_empty() { empty_pages + 1 } else { 0 };
            append(rows);
            *pages += 1;
            pause();
            after = end;
            // ASB 1.26 reads each empty page: one row with a very large ID makes that a read without an end.
            if empty_pages == MAX_EMPTY_PAGES {
                empty_pages = 0;
                let next = read_rows(database, &next_sql, [end, last].map(|row_id| row_id as f64))?;
                let Some(next) = edge(&next, "next") else { break };
                // To the page of 1.26 that has this row. A damaged table can give a row ID before the end of this page.
                after += ((next - end - 1) / OPENCODE_PAGE_ROWS).max(0) * OPENCODE_PAGE_ROWS;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::usage_sql;

    #[test]
    fn sql_uses_json_fields_never_a_bare_data_value_for_both_table_layouts() {
        let field = regex::Regex::new(r"json_(?:extract|type)\(data, '[^']*'\)").unwrap();
        let bare_data = regex::Regex::new(r"\bdata\b").unwrap();
        let since = 1_790_812_800_000_f64;
        for (table, role) in [
            ("session_message", "type in ('assistant', 'compaction')"),
            ("message", "json_extract(data, '$.role') = 'assistant'"),
        ] {
            for (has_time_created, has_session_id) in [(true, true), (true, false), (false, true), (false, false)] {
                let sql = usage_sql(since, table, has_time_created, has_session_id);
                assert!(!bare_data.is_match(&field.replace_all(&sql, "field")), "{sql}");
                assert!(sql.contains(">= 1790812800000") && sql.contains(role), "{sql}");
                assert!(sql.contains("rowid > ? and rowid <= ?"), "{sql}");
                assert_eq!(sql.contains("time_created"), has_time_created);
            }
        }
    }
}
