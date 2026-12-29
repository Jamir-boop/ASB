//! Usage of the MiniMax Code store (port of `src/usage-mcode.mjs`).

use std::fs;

use super::UsageRecord;
use super::sql_opencode::usage_record;
use crate::js;
use crate::mcode::live::mcode_store_file;
use crate::runtime_text::uninterrupted;
use crate::sqlite::query_sqlite_json;

/// The store of a data folder, when it is there.
pub fn mcode_databases(data_dir: &str) -> Vec<String> {
    let file = mcode_store_file(data_dir);
    let is_file = uninterrupted(|| fs::symlink_metadata(&file)).is_ok_and(|info| info.is_file());
    if is_file { vec![file] } else { Vec::new() }
}

fn mcode_usage_sql(since_ms: f64) -> String {
    format!(
        "select id, session_id as session, model, ts as at, input_tokens as input, output_tokens as output,
    reasoning_tokens as reasoning, cache_read_tokens as cache_read, cache_write_tokens as cache_write
    from local_runtime_token_usage where ts >= {} order by ts, id;",
        js::number_text(since_ms.trunc())
    )
}

/// One record for each model call at or after `since_ms`. An unreadable database gives no usage.
pub fn read_mcode_usage(data_dir: &str, since_ms: f64) -> Vec<UsageRecord> {
    mcode_databases(data_dir)
        .iter()
        .filter_map(|file| query_sqlite_json(file, &mcode_usage_sql(since_ms)).ok())
        .flatten()
        .filter_map(|row| usage_record("mcode", &row, since_ms))
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn mcode_usage_never_reads_the_raw_column() {
        assert!(!super::mcode_usage_sql(0.0).contains("raw"));
    }
}
