//! `test/usage-ledger.test.mjs`, the ledger, the import, the export, and the members. `usage_ledger_timers` has the tests of the timers and of the
//! requests, `usage_tiers` those of the tier start and the renamed models. `usageLedgerPath` and the test of the re-key are in `asb-core`.

use std::fs;

use asb_core::usage::report::{MAX_HOURLY_RECORDS, Machine, ScanState};
use asb_engine::HttpError;
use asb_engine::usage::SAVE_INTERVAL_MS;

use super::*;

const SAVE_ERROR: &str = "ASB could not save the usage ledger. Keep the export file and try again.";

#[test]
fn without_a_ledger_file_nothing_changes_a_deleted_transcript_drops_out_and_no_config_file_appears() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let usage = bench.service_without_ledger();
        usage.start();
        load(&usage).await;
        assert_eq!(length(&report(&usage, "30d", &[])["records"]), 1);
        bench.remove_claude("a");
        usage.refresh().await;
        assert_eq!(report(&usage, "30d", &[])["records"], json!([]));
        assert_eq!(hourly(&usage, "all")["usage"], json!([]));
        usage.stop().await;
        usage.flush().await;
        assert!(!fs::exists(bench.path("config")).unwrap());
    });
}

#[test]
fn a_91d_report_merges_the_machines_of_90d_with_one_more_first_day_and_lists_the_members_whose_first_day_may_miss_usage()
 {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7), claude_line(BASE - 40 * DAY, 2, 9)]);
        let usage = bench.service();
        load(&usage).await;
        let saved = "dddddddddddddddd";
        let codex = |hour_ms: i64, output: i64| record("codex", "gpt-test-1", hour_ms, tokens(1, 2, 3, output));
        let alone = report(&usage, "91d", &[]);
        assert_eq!(alone["firstDayIncomplete"], json!([]));
        let first = alone["buckets"]["startsMs"][0].as_i64().unwrap();
        let recent = hour_of(BASE - HOUR);
        let records = vec![codex(first + HOUR, 5), codex(hour_of(BASE - 20 * DAY), 6), codex(recent, 7)];
        let sessions = json!([{ "id": "member-chat", "app": "codex", "title": "Member chat",
            "models": [{ "model": "gpt-test-1", "tokens": token_value(1, 2, 3, 99) }] }]);
        let sessions = asb_core::usage::buckets::valid_sessions(&sessions).into();
        let live = Member { sessions, ..member(MEMBER, "engine-b", BASE, records) };
        // The saved member answers once, then is offline: its usage comes from the ledger.
        report(&usage, "91d", &[member(saved, "engine-d", BASE - DAY, vec![codex(hour_of(BASE - 10 * DAY), 8)])]);
        let retired = json!([{ "machineId": OTHER, "name": "retired",
            "records": [[hour_of(BASE - 30 * DAY), "codex", "gpt-test-1", 1, 2, 3, 9]] }]);
        usage.import_all(export_file(BASE, retired)).await.unwrap();
        let members = [live, offline(saved, "engine-d", BASE - DAY), offline(SELF, "engine-a", 0)];
        let days90 = report(&usage, "90d", &members);
        let days91 = report(&usage, "91d", &members);
        let starts = days91["buckets"]["startsMs"].as_array().unwrap();
        assert_eq!(starts.len(), 91);
        assert_eq!(starts[1..], days90["buckets"]["startsMs"].as_array().unwrap()[..]);
        assert_eq!(days91["machines"], days90["machines"]);
        let machine_ids = |items: &Value| {
            let mut ids = sorted(&rows(items, &["machineId"]));
            ids.dedup();
            ids
        };
        let all_ids = sorted(&json!([[SELF], [MEMBER], [saved], [OTHER]]));
        assert_eq!(machine_ids(&days90["machines"]), all_ids);
        let (first_day, others): (Vec<Value>, Vec<Value>) =
            days91["records"].as_array().unwrap().iter().cloned().partition(|item| item["bucket"] == 0);
        let shift = |mut item: Value| {
            item["bucket"] = (item["bucket"].as_i64().unwrap() - 1).into();
            item
        };
        assert_eq!(sorted(&others.into_iter().map(shift).collect()), sorted(&days90["records"]));
        assert_eq!(machine_ids(&days90["records"]), all_ids);
        // The extra first day has the live member hour that 90d leaves out.
        assert_eq!(rows(&first_day.into(), &["machineId", "tokens"]), json!([[MEMBER, token_value(1, 2, 3, 5)]]));
        // The offline member is listed; the live member, this machine, and the imported machine are not.
        assert_eq!(days91["firstDayIncomplete"], json!([saved]));
        assert!(days90.get("firstDayIncomplete").is_none());
        // Member sessions of a 91d reply are all-time sums, so 91d lists only the sessions of this machine.
        assert_eq!(length(&of(&days90["sessions"]["rows"], MEMBER)), 1);
        let rows91 = &days91["sessions"]["rows"];
        assert!(length(rows91) > 0 && of(rows91, SELF) == *rows91);
        // A reply at the record limit is cut unless its oldest hour reaches the first day.
        let full = |oldest_ms: i64| {
            let mut records = vec![codex(recent, 1); MAX_HOURLY_RECORDS];
            records[0] = codex(oldest_ms, 1);
            [member("eeeeeeeeeeeeeeee", "engine-e", BASE, records)]
        };
        let incomplete = |oldest_ms: i64| report(&usage, "91d", &full(oldest_ms))["firstDayIncomplete"].clone();
        assert_eq!(incomplete(first + HOUR), json!(["eeeeeeeeeeeeeeee"]));
        assert_eq!(incomplete(first), json!([]));
    });
}

/// A report without its scan state and its sessions: the usage of a deleted transcript has no session.
fn without_scan(mut report: Value) -> Value {
    for name in ["scan", "sessions"] {
        report.as_object_mut().unwrap().shift_remove(name);
    }
    report
}

#[test]
fn a_deleted_transcript_keeps_its_tokens_and_cost_in_report_and_local_hourly_with_no_double_count() {
    run(async {
        let bench = Bench::new();
        let lines = [claude_line(BASE - HOUR, 1, 7), claude_line(BASE - 3 * DAY, 2, 9)];
        bench.claude("a", &lines);
        bench.claude("b", &[claude_line(BASE - HOUR, 3, 11)]);
        let usage = bench.service();
        load(&usage).await;
        let (all, month) = (report(&usage, "all", &[]), report(&usage, "30d", &[]));
        let hours = hourly(&usage, "all")["usage"].clone();
        // Exact totals: two messages in the last hour, one three days ago.
        let expected = json!([
            [hour_of(BASE - 3 * DAY), token_value(10, 1000, 50, 9)],
            [hour_of(BASE - HOUR), token_value(20, 2000, 100, 18)],
        ]);
        assert_eq!(rows(&hours, &["hourMs", "tokens"]), expected);
        assert_eq!(output_sum(&month["records"]), 27);
        bench.remove_claude("a");
        usage.refresh().await;
        let after = report(&usage, "all", &[]);
        assert_eq!(without_scan(after.clone()), without_scan(all.clone()));
        assert_eq!(without_scan(report(&usage, "30d", &[])), without_scan(month.clone()));
        assert_eq!(hourly(&usage, "all")["usage"], hours);
        // Session a is gone: its usage stays in the totals as usage with no session, so the rows plus none still give the total.
        let sessions = |report: &Value| sorted(&rows(&report["sessions"]["rows"], &["id"]));
        assert_eq!((sessions(&all), &all["sessions"]["counts"]), (sorted(&json!([["a"], ["b"]])), &json!({ SELF: 2 })));
        assert_eq!((sessions(&after), &after["sessions"]["counts"]), (sorted(&json!([["b"]])), &json!({ SELF: 1 })));
        let of_a = all["sessions"]["rows"].as_array().unwrap().iter().find(|row| row["id"] == "a").unwrap();
        assert_eq!(after["sessions"]["none"][SELF]["tokens"], of_a["tokens"]);
        // The kept message comes back: per hour the larger value, never a sum.
        bench.claude("a", &lines);
        usage.refresh().await;
        assert_eq!(without_scan(report(&usage, "30d", &[])), without_scan(month.clone()));
        assert_eq!(hourly(&usage, "all")["usage"], hours);
        // A new engine with the same ledger and no transcripts shows the same totals after its scan.
        bench.remove_claude("a");
        bench.remove_claude("b");
        usage.stop().await;
        let next = bench.service_with_cache("other-cache");
        load(&next).await;
        assert_eq!(report(&next, "30d", &[])["records"], month["records"]);
        assert_eq!(hourly(&next, "all")["usage"], hours);
    });
}

/// The scan cache of ASB 2.0.0 had another form.
#[test]
fn a_scan_cache_of_an_older_form_is_read_again_and_the_ledger_keeps_its_counts() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        bench.claude("b", &[claude_line(BASE - DAY, 2, 9)]);
        let usage = bench.service();
        load(&usage).await;
        let hours = hourly(&usage, "all")["usage"].clone();
        usage.stop().await;
        let ledger = fs::read_to_string(bench.ledger_file()).unwrap();
        let file = bench.path("cache/usage/usage-cache.json.gz");
        write_gzip(&file, r#"{"version":3,"t":0,"fv":{"claude":1},"models":["claude-test-5"],"files":{}}"#);
        bench.remove_claude("b");
        let next = bench.service();
        load(&next).await;
        assert!(next.stats().bytes_read > 0);
        assert_eq!(hourly(&next, "all")["usage"], hours);
        next.stop().await;
        assert_eq!(fs::read_to_string(bench.ledger_file()).unwrap(), ledger);
        assert_eq!(length(&js::parse(&read_gzip(&file)).unwrap()["files"]), 1);
    });
}

#[test]
fn a_transcript_that_falls_out_of_the_newest_file_limit_still_counts() {
    run(async {
        let bench = Bench::new();
        bench.claude("old", &[claude_line(BASE - 2 * DAY, 1, 5)]);
        let old = bench.path("claude/projects/project/old.jsonl");
        asb_core::safe_file::set_file_time(old, BASE - 2 * DAY).unwrap();
        let usage = UsageService::new(UsageOptions { max_cache_files: 1, ..bench.options() });
        let cache_dir = bench.path("plain-cache");
        let plain =
            UsageService::new(UsageOptions { max_cache_files: 1, ledger_file: None, cache_dir, ..bench.options() });
        load(&usage).await;
        load(&plain).await;
        bench.claude("new", &[claude_line(BASE - HOUR, 2, 6)]);
        usage.refresh().await;
        plain.refresh().await;
        let hours = rows(&hourly(&usage, "all")["usage"], &["hourMs", "tokens"]);
        let expected = json!([
            [hour_of(BASE - 2 * DAY), token_value(10, 1000, 50, 5)],
            [hour_of(BASE - HOUR), token_value(10, 1000, 50, 6)],
        ]);
        assert_eq!(hours, expected);
        assert_eq!(output_sum(&report(&usage, "30d", &[])["records"]), 11);
        assert_eq!(output_sum(&hourly(&plain, "all")["usage"]), 6);
    });
}

#[test]
fn the_ledger_file_is_private_saved_after_the_first_scan_at_most_once_in_five_minutes_after_an_import_and_on_stop() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let usage = bench.service();
        usage.refresh().await;
        let saves = || usage.stats().ledger_saves;
        assert_eq!(saves(), 1);
        #[cfg(unix)]
        assert_eq!((mode(&bench.ledger_file()), mode(&bench.path("config/asb/usage"))), (0o600, 0o700));
        // Growth less than five minutes after the last save waits; no growth never saves.
        bench.move_clock(60_000);
        bench.claude("b", &[claude_line(BASE - 2 * HOUR, 2, 3), claude_line(BASE - 2 * HOUR, 3, 4)]);
        usage.refresh().await;
        assert_eq!(saves(), 1);
        bench.set_clock(BASE + SAVE_INTERVAL_MS - 1);
        usage.refresh().await;
        assert_eq!(saves(), 1);
        bench.move_clock(1);
        usage.refresh().await;
        assert_eq!(saves(), 2);
        bench.move_clock(2 * SAVE_INTERVAL_MS);
        usage.refresh().await;
        assert_eq!(saves(), 2);
        let record = json!([hour_of(BASE - DAY), "codex", "gpt-test-1", 1, 2, 3, 4]);
        let retired = json!([{ "machineId": OTHER, "name": "retired", "records": [record] }]);
        usage.import_all(export_file(BASE, retired)).await.unwrap();
        assert_eq!(saves(), 3);
        bench.claude("c", &[claude_line(BASE - 5 * HOUR, 4, 1)]);
        usage.refresh().await;
        assert_eq!(saves(), 3);
        usage.stop().await;
        assert_eq!(saves(), 4);
        let own = json!([
            [hour_of(BASE - 5 * HOUR), "claude", "claude-test-5", 10, 1000, 50, 1],
            [hour_of(BASE - 2 * HOUR), "claude", "claude-test-5", 20, 2000, 100, 7],
            [hour_of(BASE - HOUR), "claude", "claude-test-5", 10, 1000, 50, 7],
        ]);
        let saved = json!({
            "version": 1,
            "self": { "machineId": SELF, "name": "engine-a", "records": own },
            "machines": [{ "machineId": OTHER, "name": "retired", "exportedAtMs": BASE, "records": [record] }],
        });
        assert_eq!(fs::read_to_string(bench.ledger_file()).unwrap(), js::stringify(&saved));
    });
}

#[test]
fn a_corrupt_ledger_is_set_aside_unchanged_and_replaced_when_that_fails_no_ledger_is_written_in_the_run() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        // The time of the record is no whole hour.
        bench.write_ledger(json!([[BASE, "claude", "m", 1, 1, 1, 1]]), json!([]));
        let corrupt = fs::read_to_string(bench.ledger_file()).unwrap();
        let usage = bench.service();
        usage.refresh().await;
        let aside = format!("usage-ledger.{BASE}.bad.json");
        assert_eq!(bench.ledger_names(), [&*aside, "usage-ledger.json", "usage-tiers.json"]);
        let aside_file = bench.path(&format!("config/asb/usage/{aside}"));
        assert_eq!(fs::read_to_string(&aside_file).unwrap(), corrupt);
        assert_eq!(bench.take_logs(), [format!("ASB set aside an unreadable usage ledger: {aside}.")]);
        assert_eq!(length(&read_json(&bench.ledger_file())["self"]["records"]), 1);
        usage.stop().await;
        // A file in the place of the folder (`usage-ledger-routes.test.mjs` 90).
        let no_folder = Bench::new();
        let _ = fs::remove_dir_all(no_folder.path("config/asb/usage"));
        fs::create_dir_all(no_folder.path("config/asb")).unwrap();
        fs::write(no_folder.path("config/asb/usage"), "not a folder").unwrap();
        let retired = json!([{ "machineId": OTHER, "name": "retired",
            "records": [[hour_of(BASE - HOUR), "codex", "gpt-test-1", 1, 2, 3, 4]] }]);
        let refused = no_folder.service().import_all(export_file(BASE, retired)).await;
        assert_eq!(refused, Err(HttpError::new(500, SAVE_ERROR).exposed()));
        assert_eq!(fs::read_to_string(no_folder.path("config/asb/usage")).unwrap(), "not a folder");
        no_folder.take_logs();

        #[cfg(unix)]
        {
            // A read-only folder: the file cannot be renamed, so it stays as it is.
            fs::remove_file(aside_file).unwrap();
            write_private(&bench.ledger_file(), b"{");
            asb_core::safe_file::set_mode(bench.path("config/asb/usage"), 0o500).unwrap();
            let blocked = bench.service_with_cache("blocked-cache");
            blocked.refresh().await;
            bench.claude("b", &[claude_line(BASE - 2 * HOUR, 2, 3)]);
            blocked.refresh().await;
            let empty = json!([{ "machineId": OTHER, "name": "retired", "records": [] }]);
            let refused = blocked.import_all(export_file(BASE, empty)).await;
            assert_eq!(refused, Err(HttpError::new(500, SAVE_ERROR).exposed()));
            blocked.stop().await;
            asb_core::safe_file::set_mode(bench.path("config/asb/usage"), 0o700).unwrap();
            let line = "ASB cannot set aside its unreadable usage ledger. It saves no usage history now.";
            assert_eq!(bench.take_logs(), [line]);
            assert_eq!(blocked.stats().ledger_saves, 0);
            assert_eq!(bench.ledger_names(), ["usage-ledger.json", "usage-tiers.json"]);
            assert_eq!(fs::read_to_string(bench.ledger_file()).unwrap(), "{");
            // The history still shows in this run.
            assert_eq!(length(&hourly(&blocked, "all")["usage"]), 2);
        }
    });
}

#[test]
fn imported_machines_show_after_the_members_merge_by_max_with_members_and_self_and_a_second_import_changes_nothing() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let usage = bench.service();
        load(&usage).await;
        let member_hour = hour_of(BASE - 2 * HOUR);
        let scan = Some(ScanState { complete: true, files: 1.0, scanned_files: 1.0 });
        let reply = vec![record("codex", "gpt-test-1", member_hour, tokens(1, 2, 3, 4))];
        let members = [Member { scan, ..member(MEMBER, "engine-b", BASE - 1000, reply) }];
        let days = |count: i64| hour_of(BASE - count * DAY);
        let document = export_file(
            BASE - DAY,
            json!([
                { "machineId": OTHER, "name": "zeta", "records": [[days(3), "codex", "gpt-test-1", 100, 0, 0, 5], [days(3), "codex", "gpt-test-1", 50, 1, 0, 5]] },
                { "machineId": MEMBER, "name": "engine-b", "records": [[member_hour, "codex", "gpt-test-1", 1, 5, 0, 4], [days(4), "codex", "gpt-test-1", 0, 0, 0, 2]] },
                { "machineId": SELF, "name": "engine-a", "records": [[days(5), "claude", "claude-test-5", 1, 0, 0, 1]] },
            ]),
        );
        let imported = usage.import_all(document.clone()).await.unwrap();
        let expected = json!({ "machines": [
            { "machineId": OTHER, "name": "zeta", "hours": 1 },
            { "machineId": MEMBER, "name": "engine-b", "hours": 2 },
            { "machineId": SELF, "name": "engine-a", "hours": 1 },
        ] });
        assert_eq!(js::stringify(&imported), js::stringify(&expected));
        let first = report(&usage, "30d", &members);
        let machines = json!([
            { "machineId": SELF, "name": "engine-a", "self": true, "state": "local", "lastReportAtMs": 0 },
            { "machineId": MEMBER, "name": "engine-b", "self": false, "state": "online", "lastReportAtMs": BASE - 1000 },
            { "machineId": OTHER, "name": "zeta", "self": false, "state": "offline", "lastReportAtMs": BASE - DAY },
        ]);
        assert_eq!(first["machines"], machines);
        // The last of the 30 buckets is today.
        assert_eq!(sums(&first, OTHER), json!([["codex", "gpt-test-1", 26, token_value(100, 1, 0, 5)]]));
        // The member: the larger value per type, not a sum.
        let of_member = json!([
            ["codex", "gpt-test-1", 25, token_value(0, 0, 0, 2)],
            ["codex", "gpt-test-1", 29, token_value(1, 5, 3, 4)],
        ]);
        assert_eq!(sums(&first, MEMBER), of_member);
        // The imported copy of this machine joins its own records.
        let own = json!([
            ["claude", "claude-test-5", 24, token_value(1, 0, 0, 1)],
            ["claude", "claude-test-5", 29, token_value(10, 1000, 50, 7)],
        ]);
        assert_eq!(sums(&first, SELF), own);
        usage.import_all(document).await.unwrap();
        assert_eq!(report(&usage, "30d", &members), first);
        let ids = rows(&report(&usage, "all", &members)["machines"], &["machineId"]);
        assert_eq!(ids, json!([[SELF], [MEMBER], [OTHER]]));
    });
}

#[test]
fn every_rule_of_the_import_file_has_a_failing_case() {
    run(async {
        let bench = Bench::new();
        let usage = bench.service();
        let base =
            [json!(hour_of(BASE - HOUR)), json!("codex"), json!("gpt-test-1"), json!(1), json!(2), json!(3), json!(4)];
        let machine = json!({ "machineId": OTHER, "name": "retired", "records": [base] });
        let file = export_file(BASE - DAY, json!([machine]));
        let with = |value: &Value, name: &str, item: Value| {
            let mut value = value.clone();
            value[name] = item;
            value
        };
        let of_machine = |name: &str, item: Value| export_file(BASE - DAY, json!([with(&machine, name, item)]));
        let with_record = |record: Value| of_machine("records", json!([record]));
        let with_item = |at: usize, item: Value| {
            let mut record = base.clone();
            record[at] = item;
            with_record(json!(record))
        };
        let mut no_time = file.clone();
        no_time.as_object_mut().unwrap().shift_remove("exportedAtMs");
        let too_large = js::parse("9007199254740993").unwrap();
        let cases = [
            Value::Null,
            json!([]),
            json!("text"),
            no_time,
            with(&file, "extra", json!(1)),
            with(&file, "format", json!("other")),
            with(&file, "version", json!(2)),
            with(&file, "exportedAtMs", json!(0)),
            with(&file, "exportedAtMs", json!(1.5)),
            with(&file, "exportedAtMs", too_large),
            with(&file, "machines", json!({})),
            with(&file, "machines", json!([])),
            with(&file, "machines", json!(vec![&machine; 65])),
            with(&file, "machines", json!([null])),
            with(&file, "machines", json!([{ "machineId": OTHER, "name": "retired" }])),
            of_machine("extra", json!(1)),
            of_machine("machineId", json!("CCCCCCCCCCCCCCCC")),
            of_machine("machineId", json!("ccccccccccccccc")),
            of_machine("machineId", json!(7)),
            of_machine("name", json!("-bad")),
            of_machine("name", json!("x".repeat(33))),
            of_machine("records", json!({})),
            of_machine("records", json!(vec![&base; 500_001])),
            with_record(json!({})),
            with_record(json!(base[..6])),
            with_record(base.iter().cloned().chain([json!(1)]).collect()),
            with_item(0, json!(hour_of(BASE - HOUR) as f64 + 0.5)),
            with_item(0, json!(hour_of(BASE - HOUR).to_string())),
            with_item(0, json!(hour_of(BASE - HOUR) + 60_000)),
            with_item(0, json!(js::date_parse("2019-12-31T23:00:00Z"))),
            with_item(0, json!(hour_of(BASE) + 2 * DAY)),
            with_item(1, json!("Codex")),
            with_item(1, json!("1codex")),
            with_item(1, json!(format!("c{}", "x".repeat(64)))),
            with_item(1, json!(3)),
            with_item(2, json!("")),
            with_item(2, json!("m".repeat(201))),
            with_item(2, json!("gpt\ntest")),
            with_item(2, json!(5)),
            with_item(3, json!(-1)),
            with_item(4, json!(2.5)),
            with_item(5, json!("3")),
            with_item(6, js::parse("9007199254740992").unwrap()),
        ];
        for (index, value) in cases.into_iter().enumerate() {
            let refused = usage.import_all(value).await;
            let error = HttpError::new(400, "This file is not an ASB usage export.");
            assert_eq!(refused, Err(error), "case {index}");
        }
        // The limits themselves pass.
        let start = js::date_parse("2020-01-01T00:00:00Z");
        let record =
            json!([start, format!("c{}", "x".repeat(63)), "m".repeat(200), 0, 0, 0, 9_007_199_254_740_991_i64]);
        let name = "x".repeat(32);
        let edge = export_file(BASE - DAY, json!([{ "machineId": OTHER, "name": name, "records": [record] }]));
        let machines = json!({ "machines": [{ "machineId": OTHER, "name": name, "hours": 1 }] });
        assert_eq!(usage.import_all(edge).await, Ok(machines));
    });
}

#[test]
fn export_lists_this_machine_the_members_then_the_imported_only_machines_once_each_sorted_409_without_a_machine_id() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7), claude_line(BASE - 3 * DAY, 2, 9)]);
        let usage = bench.service();
        let zulu = "eeeeeeeeeeeeeeee";
        let days = |count: i64| hour_of(BASE - count * DAY);
        let document = json!([
            { "machineId": zulu, "name": "Zulu", "records": [[days(1), "codex", "gpt-b", 1, 1, 1, 1]] },
            { "machineId": OTHER, "name": "alpha", "records": [[days(1), "pi", "b", 1, 0, 0, 0], [days(1), "codex", "z", 2, 0, 0, 0], [days(2), "pi", "a", 3, 0, 0, 0]] },
            { "machineId": MEMBER, "name": "engine-b", "records": [[days(1), "codex", "gpt-a", 0, 0, 0, 9]] },
        ]);
        usage.import_all(export_file(BASE - DAY, document)).await.unwrap();
        let reply = |uncached: i64| vec![record("codex", "gpt-a", days(1), tokens(uncached, 0, 0, 1))];
        let members = [
            member(SELF, "engine-a", BASE, vec![record("codex", "gpt-x", hour_of(BASE), tokens(1, 1, 1, 1))]),
            member("dddddddddddddddd", "empty", BASE, Vec::new()),
            member(MEMBER, "engine-b", BASE, reply(5)),
            member(MEMBER, "engine-b", BASE, reply(7)),
        ];
        let document = export(&usage, &members).await;
        let own = json!([
            [days(3), "claude", "claude-test-5", 10, 1000, 50, 9],
            [hour_of(BASE - HOUR), "claude", "claude-test-5", 10, 1000, 50, 7],
        ]);
        let expected = json!([
            { "machineId": SELF, "name": "engine-a", "records": own },
            // Both replies of the member went into the ledger: the larger value of each.
            { "machineId": MEMBER, "name": "engine-b", "records": [[days(1), "codex", "gpt-a", 7, 0, 0, 9]] },
            { "machineId": OTHER, "name": "alpha", "records": [[days(2), "pi", "a", 3, 0, 0, 0], [days(1), "codex", "z", 2, 0, 0, 0], [days(1), "pi", "b", 1, 0, 0, 0]] },
            { "machineId": zulu, "name": "Zulu", "records": [[days(1), "codex", "gpt-b", 1, 1, 1, 1]] },
        ]);
        assert_eq!(js::stringify(&document), js::stringify(&export_file(BASE, expected)));
        // The export is a valid import file.
        assert_eq!(length(&usage.import_all(document).await.unwrap()["machines"]), 4);
        let anonymous = UsageService::new(UsageOptions {
            machine: Rc::new(Machine::default),
            cache_dir: bench.path("anonymous-cache"),
            ledger_file: Some(bench.path("anonymous/usage-ledger.json")),
            ..bench.options()
        });
        let refused = anonymous.export_all(&[]).await;
        assert_eq!(refused, Err(HttpError::new(409, "ASB has no machine ID yet. Start ASB again.")));
        assert_eq!(bench.fetches.get(), 0);
    });
}

#[cfg(unix)]
#[test]
fn a_ledger_with_open_modes_loads_and_becomes_private_a_linked_ledger_is_kept_as_it_is_and_never_written() {
    use asb_core::safe_file::set_mode;
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let days = |count: i64| hour_of(BASE - count * DAY);
        bench.write_ledger(json!([[days(3), "claude", "claude-test-5", 1, 2, 3, 4]]), json!([]));
        let folder = bench.path("config/asb/usage");
        set_mode(&folder, 0o755).unwrap();
        set_mode(bench.ledger_file(), 0o644).unwrap();
        let usage = bench.service();
        usage.refresh().await;
        let hours = rows(&hourly(&usage, "all")["usage"], &["hourMs"]);
        assert_eq!(hours, json!([[days(3)], [hour_of(BASE - HOUR)]]));
        assert_eq!(bench.ledger_names(), ["usage-ledger.json", "usage-tiers.json"]);
        assert_eq!((mode(&bench.ledger_file()), mode(&folder)), (0o600, 0o700));
        assert_eq!(usage.stats().ledger_saves, 1);
        assert_eq!(bench.take_logs(), [""; 0]);
        usage.stop().await;

        // A link at the ledger path: not read, not renamed, not replaced.
        bench.write_ledger(json!([[days(2), "claude", "claude-test-5", 1, 2, 3, 4]]), json!([]));
        let target = bench.path("elsewhere.json");
        fs::rename(bench.ledger_file(), &target).unwrap();
        let text = fs::read_to_string(&target).unwrap();
        std::os::unix::fs::symlink(&target, bench.ledger_file()).unwrap();
        let linked = bench.service_with_cache("linked-cache");
        linked.refresh().await;
        bench.claude("b", &[claude_line(BASE - 2 * HOUR, 2, 3)]);
        linked.refresh().await;
        let empty = json!([{ "machineId": OTHER, "name": "retired", "records": [] }]);
        let refused = linked.import_all(export_file(BASE - DAY, empty)).await;
        assert_eq!(refused, Err(HttpError::new(500, SAVE_ERROR).exposed()));
        linked.stop().await;
        let hours = rows(&hourly(&linked, "all")["usage"], &["hourMs"]);
        assert_eq!(hours, json!([[hour_of(BASE - 2 * HOUR)], [hour_of(BASE - HOUR)]]));
        assert_eq!(bench.take_logs(), ["ASB cannot read its usage ledger. It saves no usage history now."]);
        assert_eq!(linked.stats().ledger_saves, 0);
        assert_eq!(bench.ledger_names(), ["usage-ledger.json", "usage-tiers.json"]);
        assert_eq!(fs::read_link(bench.ledger_file()).unwrap().to_str(), Some(&*target));
        assert_eq!(fs::read_to_string(&target).unwrap(), text);
    });
}

#[test]
fn records_after_the_clock_in_the_ledger_file_load_and_its_export_leaves_them_out_and_still_imports() {
    run(async {
        let bench = Bench::new();
        let (early, late) = (hour_of(BASE - DAY), hour_of(BASE + 2 * DAY));
        let records = |app: &str, model: &str| json!([[early, app, model, 1, 0, 0, 1], [late, app, model, 1, 0, 0, 1]]);
        let retired = json!([{ "machineId": OTHER, "name": "retired", "exportedAtMs": BASE, "records": records("codex", "gpt-test-1") }]);
        bench.write_ledger(records("claude", "claude-test-5"), retired);
        let usage = bench.service();
        let document = export(&usage, &[]).await;
        assert_eq!(bench.ledger_names(), ["usage-ledger.json", "usage-tiers.json"]);
        let expected = json!([
            [SELF, [[early, "claude", "claude-test-5", 1, 0, 0, 1]]],
            [OTHER, [[early, "codex", "gpt-test-1", 1, 0, 0, 1]]],
        ]);
        assert_eq!(rows(&document["machines"], &["machineId", "records"]), expected);
        assert_eq!(length(&usage.import_all(document).await.unwrap()["machines"]), 2);
    });
}

#[test]
fn the_export_gives_this_machine_a_group_name_so_it_imports() {
    run(async {
        let bench = Bench::new();
        let machine = || Machine { machine_id: SELF.into(), name: "This PC".into() };
        let usage = UsageService::new(UsageOptions { machine: Rc::new(machine), ..bench.options() });
        let retired = json!([{ "machineId": OTHER, "name": "retired", "records": [[hour_of(BASE - DAY), "codex", "gpt-test-1", 1, 0, 0, 1]] }]);
        usage.import_all(export_file(BASE - DAY, retired)).await.unwrap();
        let document = export(&usage, &[]).await;
        let names = json!([["ThisPC"], ["retired"]]);
        assert_eq!(rows(&document["machines"], &["name"]), names);
        assert_eq!(rows(&usage.import_all(document).await.unwrap()["machines"], &["name"]), names);
    });
}

#[test]
fn member_replies_go_into_the_ledger_once_so_an_offline_member_stays_in_report_and_export_after_a_restart() {
    run(async {
        let bench = Bench::new();
        let usage = bench.service();
        load(&usage).await;
        let hour = hour_of(BASE - 2 * HOUR);
        let online =
            [member(MEMBER, "engine-b", BASE - 1000, vec![record("codex", "gpt-test-1", hour, tokens(1, 2, 3, 4))])];
        report(&usage, "30d", &online);
        usage.flush().await;
        let saves = usage.stats().ledger_saves;
        let records = json!([[hour, "codex", "gpt-test-1", 1, 2, 3, 4]]);
        let machines =
            json!([{ "machineId": MEMBER, "name": "engine-b", "exportedAtMs": BASE - 1000, "records": records }]);
        assert_eq!(read_json(&bench.ledger_file())["machines"], machines);
        // The same reply merges once, also with a later time, and the next flush saves nothing.
        let same = [Member { last_report_at_ms: BASE as f64, ..online[0].clone() }];
        report(&usage, "30d", &same);
        usage.export_all(&same).await.unwrap();
        usage.flush().await;
        assert_eq!(usage.stats().ledger_saves, saves);
        // A new list with the same records is a new reply, also at the place of a list that is gone.
        drop((online, same));
        for at_ms in 0..3 {
            let reply = vec![record("codex", "gpt-test-1", hour, tokens(1, 2, 3, 4))];
            report(&usage, "30d", &[member(MEMBER, "engine-b", BASE + at_ms, reply)]);
            usage.flush().await;
            assert_eq!(read_json(&bench.ledger_file())["machines"][0]["exportedAtMs"], BASE + at_ms);
        }

        let restarted = bench.service_with_cache("cache-2");
        load(&restarted).await;
        let offline = [offline(MEMBER, "engine-b", 0)];
        let all = report(&restarted, "all", &offline);
        let machine =
            json!({ "machineId": MEMBER, "name": "engine-b", "self": false, "state": "offline", "lastReportAtMs": 0 });
        assert_eq!(of(&all["machines"], MEMBER), json!([machine]));
        assert_eq!(sums(&all, MEMBER), json!([["codex", "gpt-test-1", 0, token_value(1, 2, 3, 4)]]));
        let exported = of(&export(&restarted, &offline).await["machines"], MEMBER);
        assert_eq!(exported, json!([{ "machineId": MEMBER, "name": "engine-b", "records": records }]));
    });
}

#[test]
fn only_valid_members_and_records_go_into_the_ledger_and_the_saved_file_loads_without_being_set_aside() {
    run(async {
        let bench = Bench::new();
        let usage = bench.service();
        load(&usage).await;
        let hour = hour_of(BASE - 2 * HOUR);
        let good = || record("codex", "gpt-test-1", hour, tokens(1, 2, 3, 4));
        let broken = Tokens { uncached: 1.5, ..Tokens::default() };
        let mixed = vec![
            good(),
            record("codex", "gpt-test-1", hour, broken),
            record("codex", "gpt-test-1", hour + 60_000, tokens(1, 2, 3, 4)),
            record("Bad App", "gpt-test-1", hour, tokens(1, 2, 3, 4)),
        ];
        let members = [
            member(MEMBER, "engine-b", BASE, mixed),
            member(OTHER, "-bad", BASE, vec![good()]),
            member("CCCCCCCCCCCCCCCC", "upper", BASE, vec![good()]),
            member("ddddddddddddddd", "short", BASE, vec![good()]),
            member(SELF, "engine-a", BASE, vec![record("codex", "self-copy", hour, tokens(1, 2, 3, 4))]),
        ];
        report(&usage, "30d", &members);
        usage.flush().await;
        let saved = read_json(&bench.ledger_file());
        let records = json!([[hour, "codex", "gpt-test-1", 1, 2, 3, 4]]);
        let machines = json!([{ "machineId": MEMBER, "name": "engine-b", "exportedAtMs": BASE, "records": records }]);
        assert_eq!(saved["machines"], machines);
        assert_eq!(saved["self"]["records"], json!([]));
        let again = bench.service_with_cache("cache-2");
        load(&again).await;
        assert_eq!(rows(&export(&again, &[]).await["machines"], &["machineId"]), json!([[SELF], [MEMBER]]));
        assert_eq!(bench.ledger_names(), ["usage-ledger.json", "usage-tiers.json"]);
    });
}

/// No baseline test: ASB 1.26 tests the text of the ID, so a list with one ID and a number pass, and the history must stay.
#[test]
fn a_machine_id_that_is_a_list_or_a_number_does_not_set_the_ledger_aside() {
    run(async {
        let bench = Bench::new();
        let records = json!([[hour_of(BASE - DAY), "codex", "gpt-test-1", 1, 0, 0, 1]]);
        let machine =
            |id: Value, name: &str| json!({ "machineId": id, "name": name, "exportedAtMs": 0, "records": records });
        bench.write_ledger(
            json!([]),
            json!([machine(json!([OTHER]), "one"), machine(json!(1_234_567_890_123_456_i64), "two")]),
        );
        let usage = bench.service();
        let machines = rows(&export(&usage, &[]).await["machines"], &["machineId", "records"]);
        assert_eq!(machines, json!([[SELF, []], [OTHER, records], ["1234567890123456", records]]));
        assert_eq!(bench.take_logs(), [""; 0]);
    });
}

/// No baseline test: with such an ID, ASB 1.26 fails in the load of the ledger, so it never renames or writes the file.
#[test]
fn a_ledger_with_an_id_that_has_no_text_stays_as_it_is() {
    run(async {
        let bench = Bench::new();
        let records = json!([[hour_of(BASE - DAY), "codex", "gpt-test-1", 1, 0, 0, 1]]);
        let id = json!([{ "toString": 1 }]);
        bench.write_ledger(
            records.clone(),
            json!([{ "machineId": id, "name": "one", "exportedAtMs": 0, "records": records }]),
        );
        let text = fs::read(bench.ledger_file()).unwrap();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let usage = bench.service();
        load(&usage).await;
        usage.stop().await;
        assert_eq!(fs::read(bench.ledger_file()).unwrap(), text);
        assert!(bench.ledger_names().iter().all(|name| !name.contains(".bad.")));
        assert_eq!(bench.take_logs(), ["ASB cannot read its usage ledger. It saves no usage history now."]);
    });
}
