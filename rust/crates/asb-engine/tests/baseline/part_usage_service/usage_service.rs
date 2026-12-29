//! `test/usage-service.test.mjs`.

use std::fs;
use std::sync::mpsc;

use asb_core::usage::report::ScanState;

use super::*;

fn claude_file(bench: &Bench) -> String {
    bench.path("claude/projects/project/a.jsonl")
}

async fn wait_complete(usage: &UsageService) {
    while report(usage, "30d", &[])["scan"]["complete"] == false {
        usage.idle().await;
    }
}

#[test]
fn report_and_local_hourly_match_the_contract_shapes_with_dedupe_cost_and_unpriced() {
    run(async {
        let bench = Bench::new();
        bench.write("codex/sessions/2026/10/rollout-a.jsonl", &[codex_rollout(BASE - 2 * HOUR, 200, 80, 50)]);
        let first_line = claude_line(BASE - HOUR, 1, 7);
        bench.claude("a", &[first_line.clone(), first_line.clone(), claude_line(BASE - 40 * DAY, 2, 9)]);
        // A resumed transcript with a copy of message 1.
        bench.claude("b", &[first_line]);
        bench.add_source("codex", "codex", "");
        bench.add_source("claude-desktop-code", "claude-app-2", "claude/projects");
        bench.add_source("opencode", "opencode", "");
        bench.write("off/sessions/rollout-off.jsonl", &[codex_rollout(BASE - HOUR, 1, 0, 1)]);
        bench.add_source("codex", "off", "");
        bench.sources.borrow_mut().last_mut().unwrap().is_enabled = false;
        let tokens = json!({ "input": 1, "output": 2, "reasoning": 3, "cache": { "read": 4, "write": 5 } });
        let data = json!({ "tokens": tokens, "model": { "id": "oc-test", "providerID": "p" } });
        write_open_code(&bench.path("opencode/opencode.db"), &[("x", "s", BASE - HOUR, data)]);

        // The member route never loads prices.
        let options = || UsageOptions { ledger_file: None, ..bench.options() };
        let member = UsageService::new(UsageOptions { cache_dir: bench.path("member-cache"), ..options() });
        assert_eq!(hourly(&member, "24h")["scan"], json!({ "complete": false, "files": 0, "scannedFiles": 0 }));
        member.idle().await;
        assert_eq!(length(&hourly(&member, "24h")["usage"]), 3);
        assert_eq!(bench.fetches.get(), 0);

        let usage = UsageService::new(options());
        let first = report(&usage, "30d", &[]);
        assert_eq!(first["scan"]["complete"], false);
        let loading = json!({ "source": "LiteLLM", "status": "loading", "fetchedAtMs": null, "models": 0 });
        assert_eq!(first["prices"], loading);
        wait_complete(&usage).await;
        usage.prices_idle().await;
        let month = report(&usage, "30d", &[]);
        let names: Vec<_> = month.as_object().unwrap().keys().collect();
        assert_eq!(names, ["period", "nowMs", "buckets", "machines", "records", "sessions", "prices", "scan"]);
        assert_eq!((&month["period"], &month["nowMs"]), (&json!("30d"), &json!(BASE)));
        assert_eq!((&month["buckets"]["unit"], length(&month["buckets"]["startsMs"])), (&json!("day"), 30));
        let machines =
            json!([{ "machineId": SELF, "name": "engine-a", "self": true, "state": "local", "lastReportAtMs": 0 }]);
        assert_eq!(month["machines"], machines);
        let fresh = json!({ "source": "LiteLLM", "status": "fresh", "fetchedAtMs": BASE, "models": 1 });
        assert_eq!((&month["prices"], bench.fetches.get()), (&fresh, 1));
        assert_eq!(month["scan"], json!({ "complete": true, "files": 3, "scannedFiles": 3 }));
        // Claude: message 1 counts once over both files; message 2 is older than 30 days.
        let (claude, codex, open_code) =
            (token_value(10, 1000, 50, 7), token_value(120, 80, 0, 50), token_value(1, 4, 5, 5));
        let cost = json!({ "uncached": 0.00005, "cacheRead": 0.0005, "cacheWrite": 0.000313, "output": 0.000175, "total": 0.001038, "savings": 0.0045 });
        let records = json!([
            { "machineId": SELF, "app": "claude", "model": "claude-test-5", "maker": "Anthropic", "bucket": 29, "tokens": claude, "cost": cost },
            { "machineId": SELF, "app": "codex", "model": "gpt-test-1", "maker": "OpenAI", "bucket": 29, "tokens": codex, "cost": null },
            { "machineId": SELF, "app": "opencode", "model": "oc-test", "maker": "Other", "bucket": 29, "tokens": open_code, "cost": null },
        ]);
        assert_eq!(js::stringify(&month["records"]), js::stringify(&records));
        assert_eq!(output_sum(&report(&usage, "90d", &[])["records"]), 7 + 9 + 50 + 5);
        // Sessions: message 1 of the resumed transcript counts once, in one session; the Codex rollout name has no session ID, so its usage has no
        // session; the OpenCode row gives its session column. No row: Unlisted session.
        let sessions = &month["sessions"];
        let claude_id = sessions["rows"][0]["id"].clone();
        assert!(claude_id == "a" || claude_id == "b");
        let expected = json!({
            "rows": [
                { "machineId": SELF, "id": claude_id, "app": "claude", "title": "Unlisted session", "tokens": claude, "cost": 0.001038 },
                { "machineId": SELF, "id": "s", "app": "opencode", "title": "Unlisted session", "tokens": open_code, "cost": 0, "unpriced": true },
            ],
            "counts": { SELF: 2 },
            "none": { SELF: { "tokens": codex, "cost": 0 } },
        });
        assert_eq!(js::stringify(sessions), js::stringify(&expected));

        // The member sessions: the tokens of each model, never a cost.
        let models = |model: &str, tokens: &Value| json!([{ "model": model, "tokens": tokens }]);
        let record = |app: &str, model: &str, hours: i64, tokens: &Value| json!({ "app": app, "model": model, "hourMs": hour_of(BASE) - hours * HOUR, "tokens": tokens });
        let expected = json!({
            "usage": [
                record("codex", "gpt-test-1", 2, &codex),
                record("claude", "claude-test-5", 1, &claude),
                record("opencode", "oc-test", 1, &open_code),
            ],
            "sessions": [
                { "id": claude_id, "app": "claude", "title": "Unlisted session", "models": models("claude-test-5", &claude) },
                { "id": "s", "app": "opencode", "title": "Unlisted session", "models": models("oc-test", &open_code) },
            ],
            "scan": { "complete": true, "files": 3, "scannedFiles": 3 },
        });
        assert_eq!(js::stringify(&hourly(&usage, "24h")), js::stringify(&expected));
        assert_eq!(Period::from_name("1y"), None);

        // A new engine starts warm from the disk cache; a deleted file drops out after the next full scan.
        fs::remove_file(bench.path("codex/sessions/2026/10/rollout-a.jsonl")).unwrap();
        let warm = UsageService::new(options());
        assert_eq!(report(&warm, "30d", &[])["scan"]["complete"], false);
        warm.idle().await;
        warm.prices_idle().await;
        assert_eq!(warm.stats().bytes_read, 0);
        let after = report(&warm, "30d", &[]);
        assert_eq!(after["scan"], json!({ "complete": true, "files": 2, "scannedFiles": 2 }));
        assert_eq!(rows(&after["records"], &["app"]), json!([["claude"], ["opencode"]]));
        // Rates younger than 24 hours come from the disk cache.
        assert_eq!((&after["prices"]["status"], bench.fetches.get()), (&json!("cached"), 1));
        let saved = js::parse(&read_gzip(&bench.path("cache/usage/usage-cache.json.gz"))).unwrap();
        assert_eq!(saved["files"].as_object().unwrap().len(), 2);
    });
}

/// The baseline measures the gaps of its event loop. Here the thread of the scan is busy, and the event loop answers without it.
#[test]
fn the_scan_is_lazy_and_does_not_block_the_event_loop() {
    run_with_threads(1, async {
        let bench = Bench::new();
        let mut expected = 0;
        for file in 0..4 {
            let line = |line: i64| claude_line(BASE - HOUR, format!("{file}-{line}"), line + 1);
            bench.claude(&format!("t{file}"), &(0..100).map(line).collect::<Vec<_>>());
            expected += 5050;
        }
        let (go, wait) = mpsc::channel::<()>();
        let busy = tokio::task::spawn_blocking(move || wait.recv());
        let usage = bench.service_without_ledger();
        for _ in 0..100 {
            let report = report(&usage, "7d", &[]);
            assert_eq!(report["scan"], json!({ "complete": false, "files": 0, "scannedFiles": 0 }));
            assert_eq!(report["records"], json!([]));
            tokio::task::yield_now().await;
        }
        go.send(()).unwrap();
        busy.await.unwrap().unwrap();
        wait_complete(&usage).await;
        let report = report(&usage, "7d", &[]);
        assert_eq!(report["scan"], json!({ "complete": true, "files": 4, "scannedFiles": 4 }));
        assert_eq!(output_sum(&report["records"]), expected);
    });
}

#[test]
fn report_merges_the_group_members_into_local_buckets_machines_and_the_scan_sum() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - 60_000, 1, 7)]);
        let usage = bench.service_without_ledger();
        load(&usage).await;
        let start = report(&usage, "7d", &[])["buckets"]["startsMs"][0].as_i64().unwrap();
        let hour = |bucket: i64, hours: i64| start + bucket * DAY + (1 + hours) * HOUR;
        let codex = |hour_ms: i64, output: i64| record("codex", "gpt-test-1", hour_ms, tokens(1, 2, 3, output));
        let scan = |complete: bool, files: f64, scanned_files: f64| Some(ScanState { complete, files, scanned_files });
        let broken = Tokens { uncached: f64::NAN, ..Tokens::default() };
        let records = vec![
            codex(hour(2, 0), 10),
            codex(hour(2, 3), 5),
            record("claude", "claude-test-5", hour(6, 0), tokens(1, 2, 3, 4)),
            // Before the first bucket: dropped.
            codex(start - 2 * HOUR, 99),
            // Not a valid record: dropped.
            record("codex", "gpt-test-1", hour(3, 0), broken),
        ];
        let alpha = Member { scan: scan(true, 5.0, 5.0), ..member(MEMBER, "alpha", BASE - 1000, records) };
        let records = vec![record("opencode", "oc-test", hour(0, 0), tokens(1, 2, 3, 1))];
        let beta =
            Member { is_online: false, scan: scan(false, 7.0, 3.0), ..member(OTHER, "beta", BASE - DAY, records) };
        let members = [alpha, beta];
        let week = report(&usage, "7d", &members);
        let machines = json!([
            { "machineId": SELF, "name": "engine-a", "self": true, "state": "local", "lastReportAtMs": 0 },
            { "machineId": MEMBER, "name": "alpha", "self": false, "state": "online", "lastReportAtMs": BASE - 1000 },
            { "machineId": OTHER, "name": "beta", "self": false, "state": "offline", "lastReportAtMs": BASE - DAY },
        ]);
        assert_eq!(week["machines"], machines);
        let expected = json!([
            [SELF, "claude", 6, token_value(10, 1000, 50, 7)],
            [MEMBER, "codex", 2, token_value(2, 4, 6, 15)],
            [MEMBER, "claude", 6, token_value(1, 2, 3, 4)],
            [OTHER, "opencode", 0, token_value(1, 2, 3, 1)],
        ]);
        assert_eq!(rows(&week["records"], &["machineId", "app", "bucket", "tokens"]), expected);
        let cost = json!({ "uncached": 0.000_005, "cacheRead": 0.000_001, "cacheWrite": 0.000_019, "output": 0.0001, "total": 0.000_125, "savings": 0.000_009 });
        assert_eq!((&week["records"][1]["cost"], &week["records"][2]["cost"]), (&Value::Null, &cost));
        assert_eq!(week["scan"], json!({ "complete": false, "files": 13, "scannedFiles": 9 }));
        let one = report(&usage, "7d", &members[..1]);
        assert_eq!(one["scan"], json!({ "complete": true, "files": 6, "scannedFiles": 6 }));
    });
}

#[test]
fn a_failing_price_download_gives_unavailable_after_it_ends() {
    run(async {
        let bench = Bench::new();
        let fetch = Rc::new(|_, _| Box::pin(async { None }) as asb_engine::usage::LocalFuture<_>);
        let usage = UsageService::new(UsageOptions { fetch, ..bench.options() });
        assert_eq!(report(&usage, "7d", &[])["prices"]["status"], "loading");
        usage.prices_idle().await;
        let expected = json!({ "source": "LiteLLM", "status": "unavailable", "fetchedAtMs": null, "models": 0 });
        assert_eq!(report(&usage, "7d", &[])["prices"], expected);
    });
}

#[test]
fn the_disk_cache_is_saved_after_the_first_scan_then_at_most_once_in_5_minutes() {
    run(async {
        let bench = Bench::new();
        let mut lines = vec![claude_line(BASE - HOUR, 1, 7)];
        bench.claude("a", &lines);
        let usage = bench.service_without_ledger();
        usage.refresh().await;
        assert_eq!(usage.stats().saves, 1);
        for (ms, saves) in [(60_000, 1), (4 * 60_000, 2)] {
            lines.push(claude_line(BASE - HOUR, lines.len() + 1, 3));
            bench.claude("a", &lines);
            bench.move_clock(ms);
            usage.refresh().await;
            assert_eq!(usage.stats().saves, saves);
        }
        assert_eq!(output_sum(&report(&usage, "7d", &[])["records"]), 13);
        // A restart with an unchanged cache writes nothing.
        let restart = bench.service_without_ledger();
        restart.refresh().await;
        assert_eq!((restart.stats().bytes_read, restart.stats().saves), (0, 0));
        assert_eq!(output_sum(&report(&restart, "7d", &[])["records"]), 13);
        assert!(fs::exists(claude_file(&bench)).unwrap());
    });
}

#[test]
fn the_open_code_query_runs_again_only_when_the_database_or_its_wal_changed() {
    run(async {
        let bench = Bench::new();
        bench.add_source("opencode", "opencode", "");
        let file = bench.path("opencode/opencode.db");
        let data = json!({ "tokens": { "input": 1, "output": 2 }, "model": "oc-test" });
        write_open_code(&file, &[("x", "s", BASE - HOUR, data)]);
        let usage = bench.service_without_ledger();
        usage.refresh().await;
        bench.move_clock(60_000);
        usage.refresh().await;
        assert_eq!(usage.stats().open_code_queries, 1);
        assert_eq!(output_sum(&report(&usage, "7d", &[])["records"]), 2);
        fs::write(format!("{file}-wal"), "").unwrap();
        usage.refresh().await;
        assert_eq!(usage.stats().open_code_queries, 2);
        assert_eq!(output_sum(&report(&usage, "7d", &[])["records"]), 2);
    });
}

#[test]
fn local_hourly_keeps_the_newest_50_000_records() {
    run(async {
        let bench = Bench::new();
        // 50,010 messages in different hours and models over the last 89 days.
        let usage = json!({ "input_tokens": 10, "output_tokens": 1 });
        let line = |index: i64| {
            usage_line(
                BASE - 2 * HOUR - index / 25 * HOUR,
                &format!("x{index}"),
                &format!("claude-test-{}", index % 25),
                &usage,
            )
        };
        bench.claude("many", &(0..50_010).map(line).collect::<Vec<_>>());
        for usage in [bench.service_without_ledger(), bench.service()] {
            usage.refresh().await;
            let hours = &hourly(&usage, "90d")["usage"];
            assert_eq!(length(hours), 50_000);
            assert_eq!(hours[49_999]["hourMs"], hour_of(BASE) - 2 * HOUR);
            assert_eq!(hours[0]["hourMs"], hour_of(BASE) - 2 * HOUR - 1999 * HOUR);
        }
    });
}

/// The report runs on the thread of all requests. A transcript can name any model.
#[test]
fn a_model_name_with_many_endings_does_not_hold_the_report() {
    run(async {
        let bench = Bench::new();
        let model = format!("m{}", "-latest".repeat(125_000));
        let usage = json!({ "input_tokens": 1, "output_tokens": 2 });
        bench.claude("a", &[usage_line(BASE - HOUR, "1", &model, &usage)]);
        let service = bench.service();
        load(&service).await;
        let start = std::time::Instant::now();
        let report = report(&service, "7d", &[]);
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
        assert_eq!(report["records"][0]["model"], model);
    });
}
