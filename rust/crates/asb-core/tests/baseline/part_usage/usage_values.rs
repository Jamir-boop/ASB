//! The usage modules against `fixtures/usage.json`, which `fixtures/make-usage.mjs` made with Node.js and the baseline modules.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};

use asb_core::data_cache::StatSignature;
use asb_core::js;
use asb_core::platform::Platform;
use asb_core::usage::buckets::*;
use asb_core::usage::format_antigravity::{AntigravityCache, read_antigravity_usage};
use asb_core::usage::format_claude::parse_claude_line;
use asb_core::usage::format_codex::{CodexScanState, parse_codex_line};
use asb_core::usage::format_grok::parse_grok_line;
use asb_core::usage::format_pi::{PiScanState, parse_pi_line};
use asb_core::usage::pricing::*;
use asb_core::usage::scan::*;
use asb_core::usage::sql_mcode::read_mcode_usage;
use asb_core::usage::sql_opencode::{open_usage_database, read_open_code_usage};
use asb_core::usage::{Part, Tokens, UsageRecord};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use flate2::read::GzDecoder;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{part_value, record_value};
use crate::support::{at, in_own_process};

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/usage.json");
    let file = std::env::var("ASB_USAGE_VALUES").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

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

fn part(value: &Value) -> Part {
    let text = |name: &str| value.get(name).and_then(Value::as_str).map(Arc::from);
    Part {
        app: text("app").unwrap(),
        model: text("model").unwrap(),
        at_ms: value["atMs"].as_f64().unwrap(),
        tokens: tokens(&value["tokens"]),
        key: text("key"),
        session: text("session"),
    }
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

/// `node:sqlite` and `zstd` give the same bytes on each system, but only the made-up files are the input here.
#[test]
fn files_that_grow_and_change() {
    let dir = tempfile::tempdir().unwrap();
    each("files", |row| {
        let file = at(&dir, str(&row[0]));
        let app = FileApp::ALL.into_iter().find(|app| app.name() == str(&row[1])).unwrap();
        let tiers = row[2].as_f64();
        let mut entry: Option<Arc<ScanEntry>> = None;
        let mut result = Vec::new();
        for (index, step) in items(&row[3]).iter().enumerate() {
            let content = BASE64_STANDARD.decode(str(&step[0])).unwrap();
            fs::write(&file, &content).unwrap();
            let mtime_ms = 1_792_490_400_000.0 + index as f64 + 0.25;
            let info = StatSignature { size: content.len() as f64, mtime_ms, ..StatSignature::default() };
            let mut bytes_read = 0;
            let scanned = scan_file(&file, &info, entry.as_ref(), app, tiers, &mut bytes_read, &mut || {}).unwrap();
            let cache = ScanCache::from_iter([("0".repeat(64), scanned.clone())]);
            let text = encode_scan_cache(&cache, tiers);
            assert_eq!(decode_scan_cache(&text, tiers).unwrap().len(), usize::from(is_saved(&scanned)), "{text}");
            result.push((json!([bytes_read, text]), json!([step[1], step[2]])));
            entry = Some(scanned);
        }
        result
    });
}

/// ASB cannot read an entry back when a time is before 1970 or a count is above 2^53, or when the Pi model has more than 300 characters.
fn is_saved(entry: &ScanEntry) -> bool {
    let is_count = |value: f64| (0.0..=9_007_199_254_740_991.0).contains(&value) && value.fract() == 0.0;
    let is_state_valid = match &entry.state {
        ReaderState::Pi(state) => js::utf16_len(&state.model) <= 300,
        _ => true,
    };
    is_state_valid
        && entry
            .records
            .iter()
            .all(|record| is_count(record.quarter) && record.tokens.to_array().into_iter().all(is_count))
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

fn gunzipped(file: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    GzDecoder::new(fs::File::open(file).unwrap()).read_to_end(&mut bytes).unwrap();
    bytes
}

/// A private folder with this private file.
fn private_file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> String {
    let file = at(dir, &format!("usage/{name}"));
    asb_core::safe_file::write_private_file(&file, Platform::CURRENT, |handle| handle.write_all(bytes)).unwrap();
    file
}

/// The files of ASB 1.26 load here, and the bytes of the new files are the ones of 1.26 without the compression. A pair of surrogates on the
/// border of two slices becomes two U+FFFD in both.
#[test]
fn saved_caches_are_valid_in_both_directions() {
    each("savedCaches", |row| {
        let dir = tempfile::tempdir().unwrap();
        let file = private_file(&dir, "usage-cache.json.gz", &BASE64_STANDARD.decode(str(&row[0])).unwrap());
        let loaded = load_usage_cache(&file, Platform::CURRENT, None).unwrap();
        let loaded_sha = sha(encode_scan_cache(&loaded, None).as_bytes());
        // The cache of the generator has the emoji that the loaded file lost.
        let mut original = loaded;
        for entry in original.values_mut() {
            let mut whole = (**entry).clone();
            let model = whole.records[0].model.trim_start_matches('x').to_owned();
            let model = whole.records[0].model.replace(&model, "\u{1f600} end \u{1f600}");
            whole.records[0].model = model.into();
            *entry = Arc::new(whole);
        }
        let original_sha = sha(encode_scan_cache(&original, None).as_bytes());
        save_usage_cache(&file, &original, Platform::CURRENT, None).unwrap();
        vec![(sha(&gunzipped(&file)), row[1].clone()), (original_sha, row[2].clone()), (loaded_sha, row[3].clone())]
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
    each("savedSessions", |row| {
        let dir = tempfile::tempdir().unwrap();
        let file = private_file(&dir, "usage-sessions.json.gz", &BASE64_STANDARD.decode(str(&row[0])).unwrap());
        let parts = load_usage_sessions(&file, Platform::CURRENT).unwrap();
        save_usage_sessions(&file, &encode_usage_sessions(&parts), Platform::CURRENT).unwrap();
        vec![(sha(&gunzipped(&file)), row[1].clone())]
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

fn session(value: &Value) -> SessionUsage {
    let models = items(&value["models"]).iter().map(|item| (str(&item["model"]).into(), tokens(&item["tokens"])));
    SessionUsage {
        app: str(&value["app"]).into(),
        id: str(&value["id"]).into(),
        title: str(&value["title"]).into(),
        models: models.collect(),
    }
}

fn priced_session(session: &PricedSession) -> Value {
    let mut value = json!({
        "app": *session.app,
        "id": *session.id,
        "title": session.title,
        "tokens": session.tokens.to_value(),
        "cost": js::number(session.cost),
    });
    if session.unpriced {
        value["unpriced"] = true.into();
    }
    value
}

#[test]
fn totals_and_sessions() {
    each("totals", |row| {
        let rates = parse_rate_table(&row[0]);
        let parts: Vec<Part> = items(&row[1]).iter().map(part).collect();
        let starts: Vec<f64> = items(&row[2]).iter().map(|start| start.as_f64().unwrap()).collect();
        let end = row[3].as_f64().unwrap_or(f64::INFINITY);
        let bucket = |record: &BucketRecord| {
            json!({
                "app": *record.app,
                "model": *record.model,
                "bucket": record.bucket,
                "tokens": record.tokens.to_value(),
                "cost": record.cost.map(Cost::to_value),
            })
        };
        let hour = |record: &HourRecord| {
            json!({
                "app": *record.app,
                "model": *record.model,
                "hourMs": js::number(record.hour_ms),
                "tokens": record.tokens.to_value(),
            })
        };
        let named: Vec<SessionUsage> = items(&row[8]).iter().map(session).collect();
        let (mut sums, none) = session_sums(&parts, starts[0], end);
        for (sum, named) in sums.iter_mut().zip(&named) {
            sum.title.clone_from(&named.title);
        }
        let priced = price_sessions(named.clone(), &rates);
        // The members of `splitHours` keep the fields that a part has; here all fields are written, so the parts of the row are too.
        let whole = |parts: &Value| list(items(parts).iter().map(|value| part_value(&part(value))));
        vec![
            (list(aggregate_buckets(&parts, &starts, end, &rates).iter().map(bucket)), row[4].clone()),
            (list(aggregate_hourly(&parts, starts[0], end).iter().map(hour)), row[5].clone()),
            (list(split_hours(parts, &starts, end).iter().map(part_value)), whole(&row[6])),
            (none.to_value(), row[7].clone()),
            (list(sums.iter().map(SessionUsage::to_value)), sessions(&row[8])),
            (list(priced.iter().map(priced_session)), reordered(&row[9])),
            (list(top_sessions(&priced, 2).into_iter().map(priced_session)), reordered(&row[10])),
            (list(member_sessions(named).iter().map(SessionUsage::to_value)), sessions(&row[11])),
        ]
    });
}

/// The sessions with the fields in the order of the member reply.
fn sessions(values: &Value) -> Value {
    list(items(values).iter().map(|value| session(value).to_value()))
}

/// The priced sessions through the fields of the report.
fn reordered(sessions: &Value) -> Value {
    let row = |value: &Value| {
        priced_session(&PricedSession {
            app: str(&value["app"]).into(),
            id: str(&value["id"]).into(),
            title: str(&value["title"]).into(),
            tokens: tokens(&value["tokens"]),
            cost: value["cost"].as_f64().unwrap(),
            unpriced: value.get("unpriced").is_some(),
        })
    };
    list(items(sessions).iter().map(row))
}

#[test]
fn sessions_of_a_member_reply() {
    each("memberTexts", |row| {
        let valid = valid_sessions(&js::parse(str(&row[0])).unwrap());
        vec![(list(valid.iter().map(SessionUsage::to_value)), row[1].clone())]
    });
}

/// The databases that the SQL texts of a row make.
fn databases(dir: &tempfile::TempDir, scripts: &Value) {
    for (file, sql) in scripts.as_object().unwrap() {
        let target = dir.path().join(file);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        rusqlite::Connection::open(&target).unwrap().execute_batch(str(sql)).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        fs::File::options().write(true).open(&target).unwrap().set_modified(time).unwrap();
    }
}

#[test]
fn open_code_databases() {
    each("openCode", |row| {
        let dir = tempfile::tempdir().unwrap();
        databases(&dir, &row[0]);
        let (folder, since) = (dir.path().to_str().unwrap(), row[1].as_f64().unwrap());
        let (mut pages, mut pauses) = (0, 0);
        let result = read_open_code_usage(folder, since, &open_usage_database, &mut pages, &mut || pauses += 1);
        assert_eq!(pages, pauses);
        vec![(records(&result), row[2].clone()), (pages.into(), row[3].clone())]
    });
}

/// The baseline reads each empty page of a gap. The port stops this after 1,000 pages, with the same records.
#[test]
fn open_code_databases_with_large_gaps_between_the_rows() {
    each("openCodeGaps", |row| {
        let dir = tempfile::tempdir().unwrap();
        databases(&dir, &row[0]);
        let folder = dir.path().to_str().unwrap();
        let mut pages = 0;
        let result = read_open_code_usage(folder, 0.0, &open_usage_database, &mut pages, &mut || {});
        assert!(pages <= 2 * 3 * 1002, "{pages}");
        vec![(records(&result), row[1].clone())]
    });
}

#[test]
fn mcode_databases() {
    each("mcode", |row| {
        let dir = tempfile::tempdir().unwrap();
        databases(&dir, &row[0]);
        vec![(records(&read_mcode_usage(dir.path().to_str().unwrap(), row[1].as_f64().unwrap())), row[2].clone())]
    });
}

#[test]
fn antigravity_databases() {
    each("antigravity", |row| {
        let dir = tempfile::tempdir().unwrap();
        databases(&dir, &row[0]);
        let (roots, since) = ([dir.path().to_str().unwrap().to_owned()], row[1].as_f64().unwrap());
        let mut cache = AntigravityCache::default();
        let mut read = || read_antigravity_usage(&roots, since, &mut cache, &open_usage_database, &mut || {});
        let result = read();
        assert_eq!(read(), result);
        vec![(records(&result), row[2].clone())]
    });
}

/// The row says if the baseline reads the damaged table without an end. The port must stop there, and the database gives no records.
#[test]
fn antigravity_databases_with_damaged_pages() {
    each("damagedAntigravity", |row| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.db");
        let mut content = Vec::new();
        GzDecoder::new(&BASE64_STANDARD.decode(str(&row[0])).unwrap()[..]).read_to_end(&mut content).unwrap();
        fs::write(&file, content).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        let mut pauses = 0;
        let result = read_antigravity_usage(
            &[dir.path().to_str().unwrap().to_owned()],
            0.0,
            &mut AntigravityCache::default(),
            &open_usage_database,
            &mut || {
                pauses += 1;
                assert!(pauses < 1000, "a read without an end");
            },
        );
        vec![(records(&result), row[2].clone())]
    });
}
