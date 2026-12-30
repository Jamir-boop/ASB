//! The usage modules against `fixtures/usage.json`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use asb_core::js;
use asb_core::usage::buckets::*;
use asb_core::usage::format_claude::parse_claude_line;
use asb_core::usage::format_codex::{CodexScanState, parse_codex_line};
use asb_core::usage::format_grok::parse_grok_line;
use asb_core::usage::format_pi::{PiScanState, parse_pi_line};
use asb_core::usage::pricing::*;
use asb_core::usage::scan::*;
use asb_core::usage::{Tokens, UsageRecord};
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{part_value, record_value};
use crate::support::in_own_process;

static VALUES: LazyLock<Value> = LazyLock::new(|| js::parse(include_str!("../../fixtures/usage.json")).unwrap());

/// Runs `check` for each row of a table, and fails with every row whose result differs. The JSON texts are compared, so the order of the keys
/// counts.
fn each(table: &str, check: impl Fn(&[Value]) -> Vec<(Value, Value)>) {
    let rows = VALUES[table].as_array().unwrap();
    assert!(!rows.is_empty(), "{table}");
    let mut failures = Vec::new();
    for row in rows {
        for (got, wanted) in check(row.as_array().unwrap()) {
            // A JSON text in the expected result can have the escape of a lone surrogate, which is U+FFFD in Rust.
            let (got, wanted) = (js::stringify(&got), js::stringify(&wanted).replace(r"\\ud83d", "\u{fffd}"));
            if got != wanted {
                let mut input = row.to_string();
                input.truncate(input.floor_char_boundary(3000));
                failures.push(format!("{input}\n  got    {got}\n  wanted {wanted}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{table}: {} of {} differ\n{}",
        failures.len(),
        rows.len(),
        failures[..failures.len().min(10)].join("\n")
    );
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn items(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn list(values: impl IntoIterator<Item = Value>) -> Value {
    values.into_iter().collect()
}

fn records(records: &[UsageRecord]) -> Value {
    list(records.iter().map(record_value))
}

fn tokens(value: &Value) -> Tokens {
    let count = |name: &str| value[name].as_f64().unwrap();
    Tokens::from_array([count("uncached"), count("cacheRead"), count("cacheWrite"), count("output")])
}

fn sha(bytes: &[u8]) -> Value {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect::<String>().into()
}

#[test]
fn claude_lines() {
    each("claude", |row| vec![(records(&parse_claude_line(str(&row[0]), row[1].as_f64())), row[2].clone())]);
}

#[test]
fn grok_lines() {
    each("grok", |row| vec![(records(&parse_grok_line(str(&row[0]))), row[1].clone())]);
}

/// The zone of the PC that made the fixture: some lines have a time with no zone.
const FIXTURE_ZONE: (&str, &str) = ("TZ", "Etc/GMT+5");

#[test]
fn pi_lines_and_their_state() {
    if in_own_process("part_usage::usage_values::pi_lines_and_their_state", &[FIXTURE_ZONE]).is_none() {
        return;
    }
    each("pi", |row| {
        let mut state = PiScanState::default();
        let read = |line: &Value| list(parse_pi_line(str(line), &mut state).iter().map(record_value));
        let result = list(items(&row[0]).iter().map(read));
        vec![(result, row[1].clone()), (state.to_value(), row[2].clone())]
    });
}

#[test]
fn codex_lines_and_their_state() {
    if in_own_process("part_usage::usage_values::codex_lines_and_their_state", &[FIXTURE_ZONE]).is_none() {
        return;
    }
    each("codex", |row| {
        let mut state = CodexScanState::default();
        let read = |line: &Value| {
            parse_codex_line(str(line), &mut state, row[1].as_f64()).as_ref().map_or(Value::Null, record_value)
        };
        let result = list(items(&row[0]).iter().map(read));
        let saved = state.to_value();
        assert_eq!(CodexScanState::from_value(&saved).as_ref(), Some(&state));
        vec![(result, row[2].clone()), (saved, row[3].clone())]
    });
}

/// The state goes on from a cache file, and the next save of the file has its bytes.
#[test]
fn codex_states_of_a_cache_file_with_other_counters() {
    each("codexStates", |row| {
        let cache = decode_scan_cache(str(&row[0]), None).unwrap();
        let Some((key, entry)) = cache.first() else { return vec![(Value::Null, row[3].clone())] };
        let mut entry = (**entry).clone();
        let ReaderState::Codex(state) = &mut entry.state else { panic!("{entry:?}") };
        let read = |line: &Value| parse_codex_line(str(line), state, None).as_ref().map_or(Value::Null, record_value);
        let result = list(items(&row[1]).iter().map(read));
        let saved = encode_scan_cache(&ScanCache::from_iter([(key.clone(), Arc::new(entry))]), None);
        vec![(result, row[2].clone()), (saved.into(), row[3].clone())]
    });
}

#[test]
fn cache_documents_of_other_versions_and_damaged_ones() {
    each("documents", |row| {
        let tiers = row[1].as_f64();
        let result = decode_scan_cache(str(&row[0]), tiers);
        let text = result.map_or_else(|_| "error".into(), |cache| encode_scan_cache(&cache, tiers));
        vec![(text.into(), row[2].clone())]
    });
}

#[test]
fn session_documents() {
    each("sessionTexts", |row| {
        let parts = decode_usage_sessions(str(&row[0]));
        let values = parts.as_ref().map_or(Value::Null, |parts| list(parts.iter().map(part_value)));
        let encoded = parts.map_or(Value::Null, |parts| encode_usage_sessions(&parts).into());
        vec![(values, row[1].clone()), (encoded, row[2].clone())]
    });
    each("pathKeys", |row| vec![(path_key(str(&row[0])).into(), row[1].clone())]);
}

#[test]
fn price_tables_and_costs() {
    let models = |table: &RateTable| Value::from(js::stringify(&rate_table_models(table)));
    each("priced", |row| {
        let table = parse_rate_table(&js::parse(str(&row[0])).unwrap());
        let saved = rate_table_from_models(&js::parse(str(&row[3])).unwrap());
        let mut result = vec![(models(&table), row[1].clone()), (models(&saved), row[4].clone())];
        for case in items(&row[2]) {
            let model = str(&case[0]);
            let rate = lookup_rate(&table, model).map_or(Value::Null, |rate| {
                json!([
                    js::number(rate.input),
                    js::number(rate.output),
                    rate.cache_read.map(js::number),
                    rate.cache_write.map(js::number)
                ])
            });
            let cost = price_tokens(&table, model, tokens(&case[2])).map_or(Value::Null, Cost::to_value);
            result.push((json!([model, rate, cost]), json!([model, case[1], case[3]])));
        }
        result
    });
    each("rounded", |row| vec![(js::number(round_usd(row[0].as_f64().unwrap())), row[1].clone())]);
}

#[test]
fn tier_tags_and_model_makers() {
    each("tiers", |row| {
        let tagged = tier_model(str(&row[0]), row[1].as_f64().unwrap(), row[2].as_bool().unwrap());
        vec![(tagged.into(), row[3].clone())]
    });
    each("makers", |row| vec![(model_maker(str(&row[0])).into(), row[1].clone())]);
}

#[test]
fn period_buckets_in_four_zones() {
    let zones: HashMap<&str, TimeZone> = ["America/Havana", "Europe/Madrid", "Asia/Kolkata", "UTC"]
        .into_iter()
        .map(|name| (name, TimeZone::get(name).unwrap()))
        .collect();
    each("buckets", |row| {
        let period = Period::from_name(str(&row[1])).unwrap();
        let buckets = period_buckets(period, row[2].as_i64().unwrap(), row[3].as_i64(), Some(&zones[str(&row[0])]));
        let starts: Vec<Value> = buckets.starts_ms.iter().map(|start| js::number(*start)).collect();
        let count = starts.len();
        let starts = if count <= 25 {
            Value::Array(starts)
        } else {
            sha(starts.iter().map(Value::to_string).collect::<Vec<_>>().join(",").as_bytes())
        };
        let got = json!([buckets.unit.name(), count, starts, js::number(buckets.end_ms)]);
        vec![(got, list(row[4..].iter().cloned()))]
    });
}

#[test]
fn sessions_of_a_member_reply() {
    each("memberTexts", |row| {
        let valid = valid_sessions(&js::parse(str(&row[0])).unwrap());
        vec![(list(valid.iter().map(SessionUsage::to_value)), row[1].clone())]
    });
}
