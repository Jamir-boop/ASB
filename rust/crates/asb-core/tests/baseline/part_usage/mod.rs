//! The baseline tests of the usage modules, and the results of these modules in Node.js.

use std::sync::Arc;

use asb_core::data_cache::path_signature;
use asb_core::js;
use asb_core::usage::scan::{FileApp, QUARTER_HOUR_MS, ScanEntry, scan_file};
use asb_core::usage::{Part, Tokens, UsageRecord};
use serde_json::{Value, json};

mod usage_aggregation;
mod usage_antigravity;
mod usage_claude;
mod usage_codex;
mod usage_grok;
mod usage_mcode;
mod usage_opencode;
mod usage_pi;
mod usage_pricing;
mod usage_rates;
mod usage_scan_cache;
mod usage_sessions;
mod usage_values;
mod usage_zstd;

fn tokens(uncached: i64, cache_read: i64, cache_write: i64, output: i64) -> Tokens {
    Tokens::from_array([uncached, cache_read, cache_write, output].map(|count| count as f64))
}

fn ms(time: &str) -> f64 {
    js::date_parse(time).unwrap() as f64
}

/// The entry of a file and the number of bytes that the scan read.
fn scan(
    file: &str,
    previous: Option<&Arc<ScanEntry>>,
    app: FileApp,
    tiers_from_ms: Option<f64>,
) -> (Arc<ScanEntry>, usize) {
    let mut bytes_read = 0;
    let info = path_signature(file).unwrap();
    let entry = scan_file(file, &info, previous, app, tiers_from_ms, &mut bytes_read, &mut || {}).unwrap();
    (entry, bytes_read as usize)
}

fn counts(entry: &ScanEntry) -> Vec<Tokens> {
    entry.records.iter().map(|record| record.tokens).collect()
}

fn entry_parts(entry: &ScanEntry) -> Vec<Part> {
    let part = |record: &asb_core::usage::scan::ScanRecord| Part {
        app: entry.app.name().into(),
        model: record.model.clone(),
        at_ms: record.quarter * QUARTER_HOUR_MS,
        tokens: record.tokens,
        key: record.key.clone(),
        session: None,
    };
    entry.records.iter().map(part).collect()
}

/// A record with the fields that the baseline gives.
fn record_value(record: &UsageRecord) -> Value {
    let mut value = json!({
        "app": record.app,
        "timestampMs": js::number(record.timestamp_ms),
        "model": record.model,
        "tokens": record.tokens.to_value(),
        "dedupeKey": record.dedupe_key,
    });
    if let Some(session) = &record.session {
        value["session"] = session.as_str().into();
    }
    value
}

fn part_value(part: &Part) -> Value {
    let mut value = json!({
        "app": *part.app,
        "model": *part.model,
        "atMs": js::number(part.at_ms),
        "tokens": part.tokens.to_value(),
    });
    for (name, text) in [("key", &part.key), ("session", &part.session)] {
        if let Some(text) = text {
            value[name] = (**text).into();
        }
    }
    value
}
