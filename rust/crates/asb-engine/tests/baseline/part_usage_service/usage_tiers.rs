//! `test/usage-ledger.test.mjs`, the start of the tier tags, their fold in the report, the hours at a bucket edge, and the renamed models.

use std::fs;

use asb_core::usage::pricing::{parse_rate_table, price_tokens};

use super::*;

fn long() -> Value {
    json!({ "input_tokens": 10, "cache_read_input_tokens": 250_000, "cache_creation_input_tokens": 50, "output_tokens": 7 })
}

fn long_line(at_ms: i64, id: &str) -> String {
    usage_line(at_ms, id, "claude-test-5", &long())
}

fn models(usage: &UsageService) -> Value {
    rows(&hourly(usage, "all")["usage"], &["model"])
}

fn tiers(from_ms: i64) -> String {
    format!("{{\"version\":1,\"fromMs\":{from_ms}}}")
}

#[test]
fn the_tier_start_0_for_a_ledger_with_no_records_of_this_machine_saved_once_and_kept() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[long_line(BASE - HOUR, "1")]);
        let usage = bench.service();
        usage.refresh().await;
        assert_eq!(fs::read_to_string(bench.tiers_file()).unwrap(), tiers(0));
        assert_eq!(models(&usage), json!([["claude-test-5[200k+]"]]));
        // The scan cache was loaded and saved with the start.
        let cache = js::parse(&read_gzip(&bench.path("cache/usage/usage-cache.json.gz"))).unwrap();
        assert_eq!(cache["tiers_from_ms"], 0);
        usage.stop().await;
        // The ledger now has records of this machine, but the saved start stays.
        let next = bench.service_with_cache("next-cache");
        next.refresh().await;
        assert_eq!(fs::read_to_string(bench.tiers_file()).unwrap(), tiers(0));
        assert_eq!(models(&next), json!([["claude-test-5[200k+]"]]));
    });
}

#[test]
fn the_tier_start_the_next_utc_hour_for_an_untagged_ledger_the_first_tagged_hour_and_a_new_value_for_a_bad_file() {
    run(async {
        let bench = Bench::new();
        let start = async || {
            let usage = bench.service();
            usage.ready().await;
            usage.stop().await;
            fs::read_to_string(bench.tiers_file()).unwrap()
        };
        // Imported machines do not count.
        let old = |app: &str, model: &str| json!([hour_of(BASE - DAY), app, model, 1, 0, 0, 1]);
        let retired = json!({ "machineId": OTHER, "name": "retired", "exportedAtMs": BASE, "records": [old("codex", "gpt-test-1")] });
        bench.write_ledger(json!([]), json!([retired]));
        assert_eq!(start().await, tiers(0));
        fs::remove_file(bench.tiers_file()).unwrap();
        bench.write_ledger(json!([old("claude", "claude-test-5")]), json!([]));
        assert_eq!(start().await, tiers(hour_of(BASE) + HOUR));
        let bad =
            [tiers(hour_of(BASE) + 1), r#"{"version":2,"fromMs":0}"#.into(), tiers(-HOUR), r#"{"fromMs":0}"#.into()];
        for bad in bad {
            write_private(&bench.tiers_file(), bad.as_bytes());
            let records = json!([
                old("claude", "claude-test-5"),
                [hour_of(BASE - 3 * HOUR), "claude", "claude-test-5[1h]", 0, 0, 1, 0],
                [hour_of(BASE - 2 * HOUR), "codex", "gpt-test-1[272k+]", 1, 0, 0, 1],
            ]);
            bench.write_ledger(records, json!([]));
            assert_eq!(start().await, tiers(hour_of(BASE - 3 * HOUR)), "{bad}");
        }
    });
}

#[test]
fn a_failed_save_of_the_tier_start_logs_once_and_keeps_the_value_for_the_run() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[long_line(BASE - HOUR, "1")]);
        // A folder in the place of the file: the rename fails.
        fs::create_dir_all(bench.tiers_file()).unwrap();
        let usage = bench.service();
        usage.refresh().await;
        usage.refresh().await;
        let line = "ASB cannot save the start of its usage price tiers. It keeps it for this run.";
        assert_eq!(bench.take_logs(), [line]);
        assert_eq!(models(&usage), json!([["claude-test-5[200k+]"]]));
    });
}

#[test]
fn without_a_ledger_file_the_tiers_start_at_0_and_no_tier_file_is_written() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[long_line(BASE - HOUR, "1")]);
        let usage = bench.service_without_ledger();
        usage.refresh().await;
        assert_eq!(models(&usage), json!([["claude-test-5[200k+]"]]));
        assert!(!fs::exists(bench.path("config")).unwrap());
    });
}

#[test]
fn no_double_count_an_untagged_ledger_hour_before_the_tier_start_and_the_live_scan_of_the_same_transcript_count_once() {
    run(async {
        let bench = Bench::new();
        // The ledger of the version before tier tags, and the transcript that it came from.
        let records = json!([[hour_of(BASE - HOUR), "claude", "claude-test-5", 10, 250_000, 50, 7]]);
        bench.write_ledger(records, json!([]));
        bench.claude("a", &[long_line(BASE - HOUR, "1")]);
        let usage = bench.service();
        load(&usage).await;
        let once = token_value(10, 250_000, 50, 7);
        assert_eq!(rows(&hourly(&usage, "all")["usage"], &["model", "tokens"]), json!([["claude-test-5", once]]));
        assert_eq!(rows(&report(&usage, "30d", &[])["records"], &["tokens"]), json!([[once]]));
        // A new request after the tier start is tagged.
        bench.set_clock(hour_of(BASE) + HOUR + 60_000);
        bench.claude("b", &[long_line(bench.now() - 1000, "2")]);
        usage.refresh().await;
        let expected = json!([["claude-test-5", hour_of(BASE - HOUR)], ["claude-test-5[200k+]", hour_of(BASE) + HOUR]]);
        assert_eq!(rows(&hourly(&usage, "all")["usage"], &["model", "hourMs"]), expected);
    });
}

#[test]
fn the_report_folds_the_tagged_parts_into_their_model_with_summed_tokens_and_costs_local_hourly_and_the_export_keep_the_tags()
 {
    run(async {
        let bench = Bench::new();
        let split = json!({ "input_tokens": 3, "cache_creation_input_tokens": 1000, "output_tokens": 2,
            "cache_creation": { "ephemeral_1h_input_tokens": 600 } });
        let at_ms = BASE - HOUR;
        let lines = [
            long_line(at_ms, "1"),
            usage_line(at_ms, "2", "claude-test-5", &split),
            claude_line(at_ms, 3, 9),
            usage_line(at_ms, "4", "unknown-test", &long()),
            usage_line(at_ms, "5", "unknown-test", &split),
        ];
        bench.claude("a", &lines);
        let usage = bench.service();
        load(&usage).await;
        let hours = hourly(&usage, "all")["usage"].clone();
        let names = [
            "claude-test-5",
            "claude-test-5[1h]",
            "claude-test-5[200k+]",
            "unknown-test",
            "unknown-test[1h]",
            "unknown-test[200k+]",
        ];
        assert_eq!(rows(&hours, &["model"]), json!(names.map(|name| [name])));
        let exported = export(&usage, &[]).await["machines"][0]["records"].clone();
        assert_eq!(exported.as_array().unwrap().iter().map(|record| record[2].clone()).collect::<Vec<_>>(), names);
        let table = parse_rate_table(
            &json!({ "claude-test-5": { "input_cost_per_token": 5e-6, "output_cost_per_token": 2.5e-5,
            "cache_read_input_token_cost": 5e-7, "cache_creation_input_token_cost": 6.25e-6 } }),
        );
        let cost_of = |record: &Value| {
            let count = |name: &str| record["tokens"][name].as_i64().unwrap();
            let tokens = tokens(count("uncached"), count("cacheRead"), count("cacheWrite"), count("output"));
            price_tokens(&table, record["model"].as_str().unwrap(), tokens).unwrap().to_value()
        };
        let costs: Vec<_> = hours.as_array().unwrap()[..3].iter().map(cost_of).collect();
        let sum = |name: &str| {
            let sum = costs.iter().map(|cost| cost[name].as_f64().unwrap()).sum::<f64>();
            js::number((sum * 1e6).round() / 1e6)
        };
        let records = &report(&usage, "30d", &[])["records"];
        let expected = json!([
            ["claude-test-5", "Anthropic", token_value(23, 251_000, 1100, 18)],
            ["unknown-test", "Other", token_value(13, 250_000, 1050, 9)],
        ]);
        assert_eq!(rows(records, &["model", "maker", "tokens"]), expected);
        for (name, cost) in records[0]["cost"].as_object().unwrap() {
            assert_eq!(*cost, sum(name), "{name}");
        }
        assert_eq!(records[1]["cost"], Value::Null);
    });
}

#[test]
fn in_a_5_30_time_zone_a_member_or_ledger_only_hour_that_crosses_a_bucket_edge_is_split_by_its_minutes() {
    run(async {
        let bench = Bench::new();
        // Local midnight in +5:30 is 18:30 UTC: the UTC hour 18:00 has 30 minutes on each local day.
        let crossing = js::date_parse("2026-10-17T18:00:00Z").unwrap();
        let inside = crossing - 5 * HOUR;
        let records =
            json!([[crossing, "codex", "gpt-test-1", 60, 0, 0, 7], [inside, "codex", "gpt-test-1", 5, 0, 0, 1]]);
        bench.write_ledger(records, json!([]));
        let members =
            [member(MEMBER, "engine-b", BASE, vec![record("codex", "gpt-test-1", crossing, tokens(61, 0, 0, 1))])];
        let sums_in = async |zone: &str| {
            let time_zone = Some(TimeZone::get(zone).unwrap());
            let usage = UsageService::new(UsageOptions { time_zone, ..bench.options() });
            usage.refresh().await;
            let report = report(&usage, "7d", &members);
            [SELF, MEMBER].map(|id| rows(&of(&report["records"], id), &["bucket", "tokens"]))
        };
        // The inside hour (13:00 UTC, 18:30 local) is in the earlier local day, with the first half of the crossing hour.
        let own = json!([[3, token_value(35, 0, 0, 5)], [4, token_value(30, 0, 0, 3)]]);
        let of_member = json!([[3, token_value(31, 0, 0, 1)], [4, token_value(30, 0, 0, 0)]]);
        assert_eq!(sums_in("Asia/Kolkata").await, [own, of_member]);
        // A whole-hour zone gives each hour to one bucket, as before.
        assert_eq!(
            sums_in("UTC").await,
            [json!([[3, token_value(65, 0, 0, 8)]]), json!([[3, token_value(61, 0, 0, 1)]])]
        );
    });
}

#[test]
fn a_model_that_a_new_version_renamed_does_not_count_two_times_in_an_hour_of_the_ledger_and_the_live_scan() {
    run(async {
        let bench = Bench::new();
        let hour = hour_of(BASE - 2 * HOUR);
        let gone = hour_of(BASE - 3 * DAY);
        let env: Env = [("PI_CODING_AGENT_SESSION_DIR".into(), bench.path("pi-sessions"))].into_iter().collect();
        // The Pi file: one call above 200k (now tagged) and a compaction (now with the model of the message before it).
        let message = json!({ "role": "assistant", "provider": "p", "model": "model-x", "usage": { "input": 250_000, "output": 9 } });
        let lines = [
            json!({ "id": "m1", "type": "message", "timestamp": iso(hour + 60_000), "message": message }),
            json!({ "id": "c1", "type": "compaction", "timestamp": iso(hour + 60_000), "usage": { "input": 100, "output": 1 } }),
        ];
        let file = "pi-sessions/project/2026-10-20T00-00-00-000Z_123e4567-e89b-12d3-a456-426614174000.jsonl";
        bench.write(file, &lines.map(|line| js::stringify(&line)));
        // The ledger of the old version: the untagged model, Tools/summaries with 30 more tokens from a file that is gone, and an hour whose
        // files are all gone.
        let old = json!([
            [gone, "pi", "Tools/summaries", 50, 0, 0, 5],
            [hour, "pi", "Tools/summaries", 130, 0, 0, 1],
            [hour, "pi", "model-x", 250_000, 0, 0, 9],
        ]);
        bench.write_ledger(old.clone(), json!([]));
        let counts = |records: &Value| -> Vec<i64> {
            records.as_array().unwrap().iter().map(|record| record["tokens"]["uncached"].as_i64().unwrap()).collect()
        };
        let check = |usage: &UsageService| {
            let hours = hourly(usage, "all")["usage"].clone();
            let names = json!([
                [gone, "Tools/summaries"],
                [hour, "model-x"],
                [hour, "model-x[200k+]"],
                [hour, "Tools/summaries"]
            ]);
            assert_eq!(rows(&hours, &["hourMs", "model"]), names);
            assert_eq!(counts(&hours), [50, 100, 250_000, 30]);
            assert_eq!(counts(&report(usage, "all", &[])["records"]).iter().sum::<i64>(), 250_000 + 100 + 30 + 50);
        };
        // Before the scan (the old ledger) and after it.
        let service = |cache: &str| {
            UsageService::new(UsageOptions { env: env.clone(), cache_dir: bench.path(cache), ..bench.options() })
        };
        let usage = service("cache");
        usage.ready().await;
        assert_eq!(counts(&hourly(&usage, "all")["usage"]).iter().sum::<i64>(), 250_000 + 130 + 50);
        usage.refresh().await;
        check(&usage);
        usage.stop().await;
        let saved = json!([
            [gone, "pi", "Tools/summaries", 50, 0, 0, 5],
            [hour, "pi", "Tools/summaries", 30, 0, 0, 0],
            [hour, "pi", "model-x", 100, 0, 0, 1],
            [hour, "pi", "model-x[200k+]", 250_000, 0, 0, 9],
        ]);
        assert_eq!(read_json(&bench.ledger_file())["self"]["records"], saved);
        // The file is gone: the ledger keeps the new models and the hours still count once.
        fs::remove_file(bench.path(file)).unwrap();
        let later = service("later-cache");
        later.refresh().await;
        check(&later);
        // An export of the old ledger imported again does not bring the old model back to that hour.
        let old = json!([{ "machineId": SELF, "name": "engine-a", "records": [old[1], old[2]] }]);
        later.import_all(export_file(BASE, old)).await.unwrap();
        check(&later);
    });
}

#[test]
fn a_member_reply_with_renamed_models_replaces_the_old_models_of_its_hours_in_the_saved_copy() {
    run(async {
        let bench = Bench::new();
        let hour = hour_of(BASE - 2 * HOUR);
        let usage = bench.service();
        usage.refresh().await;
        let reply = |model: &str| {
            let records = vec![
                record("opencode", model, hour, tokens(250_000, 0, 0, 1)),
                record("opencode", "model-z", hour, tokens(5, 0, 0, 1)),
            ];
            [member(MEMBER, "engine-b", BASE, records)]
        };
        report(&usage, "24h", &reply("model-y"));
        let after = report(&usage, "24h", &reply("model-y[200k+]"));
        let expected = json!([["model-y", token_value(250_000, 0, 0, 1)], ["model-z", token_value(5, 0, 0, 1)]]);
        assert_eq!(rows(&of(&after["records"], MEMBER), &["model", "tokens"]), expected);
        // Offline: the saved copy alone.
        let offline = report(&usage, "24h", &[offline(MEMBER, "engine-b", BASE)]);
        assert_eq!(rows(&of(&offline["records"], MEMBER), &["model", "tokens"]), expected);
    });
}
