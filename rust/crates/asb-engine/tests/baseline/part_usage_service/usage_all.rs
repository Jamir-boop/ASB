//! `test/usage-all.test.mjs`.

use std::fs;

use asb_core::safe_file::set_file_time;

use super::*;

const OLD: i64 = BASE - 120 * DAY;

fn at(time: &str) -> i64 {
    js::date_parse(time).unwrap()
}

#[test]
fn all_time_uses_local_and_member_weeks_including_a_120_day_old_transcript_and_its_old_hour() {
    run(async {
        let bench = Bench::new();
        bench.claude("old", &[claude_line(OLD, "old", 5)]);
        set_file_time(bench.path("claude/projects/project/old.jsonl"), OLD).unwrap();
        let usage = bench.service_without_ledger();
        usage.refresh().await;
        let member_at = at("2025-12-15T12:00:00Z");
        let invalid = Tokens { output: f64::NAN, ..Tokens::default() };
        let records =
            vec![record("pi", "mimo-test", member_at, tokens(2, 3, 4, 5)), record("pi", "invalid", 0, invalid)];
        let all = report(&usage, "all", &[member("member", "", 0, records)]);
        // From the Monday 2025-12-15 to the week of 2026-10-20: 310 days, so Monday weeks.
        let buckets = &all["buckets"];
        assert_eq!((&buckets["unit"], &buckets["firstMs"]), (&json!("week"), &json!(member_at)));
        let starts = buckets["startsMs"].as_array().unwrap();
        assert_eq!(
            (starts[0].as_i64(), starts.last().unwrap().as_i64()),
            (Some(at("2025-12-15")), Some(at("2026-10-19")))
        );
        // 2026-06-22 is the Monday of the local transcript.
        let week = starts.iter().position(|start| *start == at("2026-06-22")).unwrap();
        let expected = json!([[SELF, "claude", week], ["member", "pi", 0]]);
        assert_eq!(rows(&all["records"], &["machineId", "app", "bucket"]), expected);
        assert_eq!(report(&usage, "90d", &[])["records"], json!([]));
        let hours = json!([{ "app": "claude", "model": "claude-test-5", "hourMs": hour_of(OLD), "tokens": token_value(10, 1000, 50, 5) }]);
        assert_eq!(js::stringify(&hourly(&usage, "all")["usage"]), js::stringify(&hours));
        assert_eq!(hourly(&usage, "90d")["usage"], json!([]));
    });
}

#[test]
fn all_time_starts_at_the_first_real_usage_bad_member_hours_and_zero_token_parts_add_no_bucket() {
    run(async {
        let bench = Bench::new();
        let zero =
            usage_line(at("2026-01-10"), "zero", "claude-test", &json!({ "input_tokens": 0, "output_tokens": 0 }));
        bench.claude("a", &[zero, claude_line(at("2026-03-10"), "march", 5)]);
        let usage = bench.service_without_ledger();
        usage.refresh().await;
        let mut records: Vec<_> = [0.0, -1e17, 8.64e15 + 1.0]
            .map(|hour_ms| HourRecord { hour_ms, ..record("pi", "m", 0, tokens(2, 3, 4, 5)) })
            .into();
        records.push(record("pi", "m", at("2025-06-01"), tokens(0, 0, 0, 0)));
        let all = report(&usage, "all", &[member("member", "", 0, records)]);
        let weeks: Vec<_> = (0..33).map(|index| at("2026-03-09") + 7 * DAY * index).collect();
        assert_eq!(all["buckets"], json!({ "unit": "week", "startsMs": weeks, "firstMs": at("2026-03-10") }));
        // The member hours before 2020 fall before the first bucket and are dropped.
        assert_eq!(rows(&all["records"], &["machineId", "bucket"]), json!([[SELF, 0], ["member", 32]]));
    });
}

#[test]
fn all_time_with_no_records_has_one_day_today_and_no_first_time() {
    run(async {
        let bench = Bench::new();
        let usage = bench.service_without_ledger();
        usage.refresh().await;
        let all = report(&usage, "all", &[]);
        assert_eq!(
            js::stringify(&all["buckets"]),
            format!("{{\"unit\":\"day\",\"startsMs\":[{}],\"firstMs\":null}}", at("2026-10-20"))
        );
        assert!(report(&usage, "30d", &[])["buckets"].get("firstMs").is_none());
        assert_eq!(all["records"], json!([]));
    });
}

#[test]
fn the_newest_file_limit_is_applied_before_reading_and_unchanged_scans_read_no_bytes() {
    run(async {
        let bench = Bench::new();
        for index in 0..3 {
            bench.claude(&index.to_string(), &[claude_line(OLD, index, 5)]);
            set_file_time(bench.path(&format!("claude/projects/project/{index}.jsonl")), OLD + index * 1000).unwrap();
        }
        let service = || UsageService::new(UsageOptions { max_cache_files: 2, ledger_file: None, ..bench.options() });
        let usage = service();
        usage.refresh().await;
        assert_eq!(hourly(&usage, "all")["scan"]["files"], 2);
        assert_eq!(output_sum(&hourly(&usage, "all")["usage"]), 10);
        let bytes = usage.stats().bytes_read;
        assert!(bytes > 0);
        usage.refresh().await;
        assert_eq!(usage.stats().bytes_read, bytes);
        let warm = service();
        warm.refresh().await;
        assert_eq!(warm.stats().bytes_read, 0);
        assert_eq!(output_sum(&hourly(&warm, "all")["usage"]), 10);
    });
}

#[test]
fn version_1_pruned_caches_rebuild_an_unchanged_file_and_recover_its_old_record() {
    run(async {
        let bench = Bench::new();
        let line = claude_line(OLD, "old", 5);
        bench.claude("old", std::slice::from_ref(&line));
        bench.service_without_ledger().refresh().await;
        let file = bench.path("cache/usage/usage-cache.json.gz");
        let mut cache = js::parse(&read_gzip(&file)).unwrap();
        cache["version"] = 1.into();
        for entry in cache["files"].as_object_mut().unwrap().values_mut() {
            entry["r"] = json!([]);
        }
        write_gzip(&file, &js::stringify(&cache));
        let usage = bench.service_without_ledger();
        usage.refresh().await;
        assert!(usage.stats().bytes_read > line.len() as u64);
        assert_eq!(report(&usage, "all", &[])["records"][0]["tokens"], token_value(10, 1000, 50, 5));
        assert_eq!(js::parse(&read_gzip(&file)).unwrap()["version"], 3);
        assert!(fs::exists(&file).unwrap());
    });
}
