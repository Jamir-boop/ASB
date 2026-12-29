//! `test/usage-parts.test.mjs`: the parts are summed once per change (per app, model, and quarter hour), and the reports must give exactly the
//! records of the single parts.

use std::collections::HashMap;
use std::fs;

use asb_core::usage::buckets::{aggregate_buckets, aggregate_hourly, period_buckets};
use asb_core::usage::pricing::RateTable;
use asb_core::usage::report::MAX_HOURLY_RECORDS;
use asb_core::usage::scan::{QUARTER_HOUR_MS, ScanCache, load_usage_cache};
use asb_core::usage::sql_opencode::{open_usage_database, read_open_code_usage};
use asb_core::usage::{Part, UsageRecord};

use super::*;

const NOW: i64 = 1_792_498_051_000;

fn line(at_ms: i64, id: &str, output: i64) -> String {
    let model = if id.starts_with('b') { "claude-test-b" } else { "claude-test-a" };
    let usage = json!({ "input_tokens": 3, "cache_read_input_tokens": 5, "cache_creation_input_tokens": 7, "output_tokens": output });
    usage_line(at_ms, id, model, &usage)
}

/// Every record of the cache, by file key, then OpenCode with its own time. A repeated key is one part: the first copy gives its app, model, and
/// time, and each count is the largest of all copies.
fn single_parts(cache: &ScanCache, open_code: &[UsageRecord]) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    let mut keyed = HashMap::new();
    let mut files: Vec<_> = cache.iter().collect();
    files.sort_by_key(|(key, _)| *key);
    for (_, entry) in files {
        for record in &entry.records {
            if let Some(kept) = record.key.as_ref().and_then(|key| keyed.get(key)) {
                let kept: &mut Part = &mut parts[*kept];
                kept.tokens = kept.tokens.zip(record.tokens, f64::max);
                continue;
            }
            if let Some(key) = &record.key {
                keyed.insert(key.clone(), parts.len());
            }
            parts.push(Part {
                app: entry.app.name().into(),
                model: record.model.clone(),
                at_ms: record.quarter * QUARTER_HOUR_MS,
                tokens: record.tokens,
                key: record.key.clone(),
                session: None,
            });
        }
    }
    parts.extend(open_code.iter().map(|record| Part {
        app: record.app.into(),
        model: record.model.as_str().into(),
        at_ms: record.timestamp_ms,
        tokens: record.tokens,
        key: None,
        session: None,
    }));
    parts
}

#[test]
fn summed_parts_give_the_same_report_and_local_hourly_records_as_the_single_parts_in_three_time_zones() {
    let bench = Bench::new();
    bench.set_clock(NOW);
    // Two copies of each of two keys: whichever file comes first, one key has its first copy outside the 24h window.
    let lines = |name: &str, first: &str, second: &str, output: i64| {
        let mut lines = vec![line(NOW - 40 * DAY, first, output), line(NOW - 2 * HOUR, second, output + 2)];
        lines.extend((0..40).map(|index| {
            line(NOW - index * 37 * 60_000 - index * index * 3 * HOUR, &format!("{name}{index}"), index + 1)
        }));
        lines
    };
    bench.claude("x", &lines("a", "k1", "k2", 11));
    bench.claude("y", &lines("b", "k2", "k1", 17));
    bench.add_source("opencode", "opencode", "");
    let at = |time: &str| js::date_parse(time).unwrap();
    // Times inside quarter hours, also a few milliseconds before and after an hour.
    let times = [
        NOW - HOUR,
        NOW - 7 * 60_000,
        at("2026-10-20T09:59:59.999Z"),
        at("2026-10-20T10:00:00.001Z"),
        NOW - 3 * DAY - 14 * 60_000,
        at("2026-07-31T23:52:00Z"),
        at("2026-08-01T00:03:00Z"),
    ];
    let ids = ["o0", "o1", "o2", "o3", "o4", "o5", "o6"];
    let row = |index: usize| {
        let cache = json!({ "read": 4, "write": index });
        let tokens = json!({ "input": index + 1, "output": 2, "reasoning": 1, "cache": cache });
        (ids[index], "s", times[index], json!({ "tokens": tokens, "model": { "id": format!("oc-{}", index % 2) } }))
    };
    write_open_code(&bench.path("opencode/opencode.db"), &std::array::from_fn::<_, 7, _>(row));
    for zone in ["UTC", "America/New_York", "Asia/Kathmandu"] {
        run(async {
            let zone = TimeZone::get(zone).unwrap();
            let options = UsageOptions {
                ledger_file: None,
                time_zone: Some(zone.clone()),
                refresh_ms: i64::MAX,
                ..bench.options()
            };
            // The price list has no model of the test.
            let fetch = Rc::new(|_, _| Box::pin(async { None }) as asb_engine::usage::LocalFuture<_>);
            let usage = UsageService::new(UsageOptions { fetch, ..options });
            usage.refresh().await;
            let cache = load_usage_cache(&bench.path("cache/usage/usage-cache.json.gz"), Platform::CURRENT, Some(0.0));
            let open_code =
                read_open_code_usage(&bench.path("opencode"), 0.0, &open_usage_database, &mut 0, &mut || {});
            let parts = single_parts(&cache.unwrap(), &open_code);
            let count = |app: &str| parts.iter().filter(|part| &*part.app == app).count();
            assert_eq!((count("claude"), count("opencode")), (82, 7));
            for period in Period::ALL {
                let first_ms = parts.iter().map(|part| part.at_ms as i64).min();
                let buckets = period_buckets(period, NOW, first_ms.filter(|_| period == Period::All), Some(&zone));
                let expected: Value =
                    aggregate_buckets(&parts, &buckets.starts_ms, buckets.end_ms, &RateTable::default())
                        .iter()
                        .map(|record| json!([*record.app, *record.model, record.bucket, record.tokens.to_value()]))
                        .collect();
                let report = report(&usage, period.name(), &[]);
                assert_eq!(
                    report["buckets"]["startsMs"],
                    json!(buckets.starts_ms.iter().map(|at_ms| *at_ms as i64).collect::<Vec<_>>())
                );
                assert_eq!(sums(&report, SELF), expected, "{zone:?} {period:?}");
                let since_ms = match period {
                    Period::All => 0,
                    _ => hour_of(NOW - period.days().unwrap_or(1) * DAY - HOUR),
                };
                let hours = aggregate_hourly(&parts, since_ms as f64, (NOW + HOUR) as f64);
                assert!(hours.len() < MAX_HOURLY_RECORDS);
                let hours: Value = hours
                    .iter()
                    .map(|hour| json!([*hour.app, *hour.model, hour.hour_ms as i64, hour.tokens.to_value()]))
                    .collect();
                assert_eq!(rows(&hourly(&usage, period.name())["usage"], &["app", "model", "hourMs", "tokens"]), hours);
            }
            // The parts were built once for all the calls above, one for each repeated key; these single parts are in different quarter hours.
            assert_eq!((usage.stats().part_builds, usage.stats().parts), (1, parts.len()));
        });
    }
}

#[test]
fn a_scan_that_changed_nothing_keeps_the_parts_and_a_changed_file_builds_them_again() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[line(BASE - HOUR, "a1", 5)]);
        bench.add_source("opencode", "opencode", "");
        let data = json!({ "tokens": { "input": 1, "output": 2 }, "model": { "id": "oc-test" } });
        write_open_code(&bench.path("opencode/opencode.db"), &[("o", "s", BASE - HOUR, data)]);
        let usage = bench.service_without_ledger();
        for _ in 0..2 {
            usage.refresh().await;
            assert_eq!(length(&report(&usage, "24h", &[])["records"]), 2);
            assert_eq!(usage.stats().part_builds, 1);
        }
        bench.claude("a", &[line(BASE - HOUR, "a1", 5), line(BASE - HOUR, "a2", 5)]);
        usage.refresh().await;
        assert_eq!(report(&usage, "24h", &[])["records"][0]["tokens"]["output"], 10);
        assert_eq!(usage.stats().part_builds, 2);
        // A database that is gone builds them again too.
        fs::remove_file(bench.path("opencode/opencode.db")).unwrap();
        bench.move_clock(60_000);
        usage.refresh().await;
        assert_eq!(length(&report(&usage, "24h", &[])["records"]), 1);
        assert_eq!(usage.stats().part_builds, 3);
    });
}

#[test]
fn two_transcript_files_with_the_same_message_key_count_it_once_with_the_larger_counts() {
    run(async {
        let bench = Bench::new();
        // The resumed copy ended while the reply still streamed (output 50); the original has the final count (output 120).
        bench.claude("a", &[line(BASE - HOUR, "k", 50)]);
        bench.claude("b", &[line(BASE - HOUR, "k", 120)]);
        let usage = bench.service_without_ledger();
        usage.refresh().await;
        let expected = json!([[token_value(3, 5, 7, 120)]]);
        assert_eq!(rows(&report(&usage, "24h", &[])["records"], &["tokens"]), expected);
        assert_eq!(rows(&hourly(&usage, "24h")["usage"], &["tokens"]), expected);
    });
}
