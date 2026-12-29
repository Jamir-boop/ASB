//! `test/usage-sessions.test.mjs`, the tests with the service, and `test/usage-mcode.test.mjs`, the one with the service. The other tests of the two
//! files are in `asb-core`.

use std::fs;
use std::path::Path;

use asb_core::usage::buckets::valid_sessions;
use asb_core::usage::report::{TOP_SESSIONS, UNLISTED_SESSION};

use super::*;

fn uuid(number: u32) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

fn grok_line(at_ms: i64) -> String {
    let usage = json!({ "inputTokens": 9, "outputTokens": 3 });
    let update = json!({ "sessionUpdate": "turn_completed", "prompt_id": "p-1", "usage": usage });
    js::stringify(&json!({ "timestamp": at_ms, "params": { "sessionId": "g-test", "update": update } }))
}

fn pi_line(at_ms: i64) -> String {
    let message =
        json!({ "role": "assistant", "provider": "test", "model": "mimo-test", "usage": { "input": 4, "output": 2 } });
    js::stringify(&json!({ "type": "message", "id": "pi-1", "timestamp": iso(at_ms), "message": message }))
}

fn field_sum(items: &Value, name: &str) -> f64 {
    items.as_array().unwrap().iter().map(|item| item[name].as_f64().unwrap()).sum()
}

fn hours_of(reply: &Value) -> Vec<HourRecord> {
    let count = |item: &Value, name: &str| item["tokens"][name].as_i64().unwrap();
    let hour = |item: &Value| {
        let tokens =
            tokens(count(item, "uncached"), count(item, "cacheRead"), count(item, "cacheWrite"), count(item, "output"));
        record(item["app"].as_str().unwrap(), item["model"].as_str().unwrap(), item["hourMs"].as_i64().unwrap(), tokens)
    };
    reply["usage"].as_array().unwrap().iter().map(hour).collect()
}

#[test]
fn session_sums_of_made_up_codex_claude_grok_pi_and_open_code_transcripts_with_board_titles() {
    run(async {
        let bench = Bench::new();
        // The start of the first bucket of 7d.
        let week = js::date_parse("2026-10-14").unwrap();
        bench.write(
            &format!("codex/sessions/2026/10/rollout-2026-10-20T10-00-00-{}.jsonl", uuid(1)),
            &[codex_rollout(BASE - HOUR, 40, 0, 30)],
        );
        // A rollout name with no session ID: usage with no session.
        bench.write("codex/sessions/2026/10/rollout-old.jsonl", &[codex_rollout(BASE - 2 * HOUR, 40, 0, 11)]);
        bench.claude(&uuid(2), &[claude_line(BASE - HOUR, 1, 7), claude_line(BASE - 2 * HOUR, 2, 5)]);
        // A resumed transcript with a copy of message 1, and one message of its own.
        bench.claude(&uuid(3), &[claude_line(BASE - HOUR, 1, 7), claude_line(BASE - 3 * HOUR, 3, 13)]);
        // A subagent transcript belongs to the session folder above it.
        bench.claude(&format!("{}/subagents/agent-a1", uuid(2)), &[claude_line(BASE - 4 * HOUR, 4, 17)]);
        // One message on the first 7d bucket start, one just before it.
        bench.claude(&uuid(5), &[claude_line(week, 5, 19), claude_line(week - 1, 6, 23)]);
        bench.write(".grok/sessions/g-7/updates.jsonl", &[grok_line(BASE - HOUR)]);
        bench.write(
            &format!(".pi/agent/sessions/w/2026-10-20T10-00-00-000Z_{}.jsonl", uuid(4)),
            &[pi_line(BASE - HOUR)],
        );
        let data = json!({ "model": "oc-test", "tokens": { "input": 3, "output": 4 } });
        write_open_code(&bench.path("opencode/opencode.db"), &[("o1", "ses_test1", BASE - HOUR, data)]);
        bench.add_source("codex", "codex", "");
        let member_sources = bench.sources.borrow().clone();
        bench.add_source("opencode", "opencode", "");
        let usage = bench.service_without_ledger();
        load(&usage).await;
        let title = |app: &str, id: &str| {
            let title = match app {
                "codex" if id == uuid(1) => "release-plan",
                "claude" if id == uuid(2) => "docs",
                "codex" if id == uuid(2) => "wrong app",
                _ => "",
            };
            title.to_owned()
        };
        let report = usage.report(Period::Days7, &[], &title);
        let sessions = &report["sessions"]["rows"];
        let expected = json!([
            ["claude", uuid(2), "docs"],
            ["claude", uuid(3), UNLISTED_SESSION],
            ["claude", uuid(5), UNLISTED_SESSION],
            ["codex", uuid(1), "release-plan"],
            ["grok", "g-7", UNLISTED_SESSION],
            ["opencode", "ses_test1", UNLISTED_SESSION],
            ["pi", uuid(4), UNLISTED_SESSION],
        ]);
        assert_eq!(sorted(&rows(sessions, &["app", "id", "title"])), sorted(&expected));
        assert_eq!(report["sessions"]["counts"], json!({ SELF: 7 }));
        let row = |app: &str, id: &str| {
            let found = sessions.as_array().unwrap().iter().find(|row| row["app"] == app && row["id"] == id);
            found.unwrap().clone()
        };
        let output = |id: u32| row("claude", &uuid(id))["tokens"]["output"].as_i64().unwrap();
        // Message 1 counts once over both copies, and the subagent message in its parent session.
        assert_eq!(output(2) + output(3), 7 + 5 + 13 + 17);
        assert!([7 + 5 + 17, 5 + 17].contains(&output(2)));
        // Period bounds: the message on the first bucket start counts, the one 1 ms before does not.
        assert_eq!(output(5), 19);
        let all = usage.report(Period::All, &[], &title);
        let of_five = all["sessions"]["rows"].as_array().unwrap().iter().find(|row| row["id"] == uuid(5)).unwrap();
        assert_eq!(of_five["tokens"]["output"], 19 + 23);
        // Claude sessions are priced with the rates of the records; the others have no price.
        let claude = |items: &Value| -> Value {
            items.as_array().unwrap().iter().filter(|item| item["app"] == "claude").cloned().collect()
        };
        let cost_of_records = |items: &Value| {
            field_sum(
                &rows(&claude(items), &["cost"]).as_array().unwrap().iter().map(|cost| cost[0].clone()).collect(),
                "total",
            )
        };
        assert!((cost_of_records(&report["records"]) - field_sum(&claude(sessions), "cost")).abs() < 1e-5);
        assert_eq!(row("codex", &uuid(1))["unpriced"], true);
        // The session sums plus the usage with no session equal the local total, per token type.
        let none = &report["sessions"]["none"][SELF]["tokens"];
        for name in ["uncached", "cacheRead", "cacheWrite", "output"] {
            let sum = |items: &Value| -> i64 {
                items.as_array().unwrap().iter().map(|item| item["tokens"][name].as_i64().unwrap()).sum()
            };
            assert_eq!(sum(sessions) + none[name].as_i64().unwrap(), sum(&report["records"]), "{name}");
        }
        assert_eq!(none["output"], 11);
        // The member reply: the same sums over its hours, with titles and the tokens of each model, no cost.
        let hourly = usage.local_hourly(Period::Days7, &title);
        assert_eq!(length(&hourly["sessions"]), 7);
        for session in hourly["sessions"].as_array().unwrap() {
            assert_eq!(session.as_object().unwrap().keys().collect::<Vec<_>>(), ["id", "app", "title", "models"]);
            let app = session["app"].as_str().unwrap();
            assert_eq!(session["title"], row(app, session["id"].as_str().unwrap())["title"]);
            assert_eq!(session["models"][0].as_object().unwrap().keys().collect::<Vec<_>>(), ["model", "tokens"]);
        }

        // A member with no price table: its reply has no cost, and the asking side prices its sessions with the table of its records.
        *bench.sources.borrow_mut() = member_sources;
        let laptop = UsageService::new(UsageOptions {
            ledger_file: None,
            cache_dir: bench.path("member-cache"),
            ..bench.options()
        });
        laptop.refresh().await;
        let reply = laptop.local_hourly(Period::Hours24, &title);
        assert!(!js::stringify(&reply["sessions"]).contains("cost"));
        let sessions = valid_sessions(&reply["sessions"]);
        assert_eq!(sessions.len(), length(&reply["sessions"]));
        let asking = |usage: Vec<HourRecord>, sessions: Value| {
            [Member { sessions: valid_sessions(&sessions).into(), ..member(MEMBER, "laptop", 0, usage) }]
        };
        let asked = usage.report(Period::Hours24, &asking(hours_of(&reply), reply["sessions"].clone()), &title);
        let member_rows = claude(&of(&asked["sessions"]["rows"], MEMBER));
        assert_eq!(length(&member_rows), 2);
        for row in member_rows.as_array().unwrap() {
            assert!(row["cost"].as_f64().unwrap() > 0.0 && row.get("unpriced").is_none());
        }
        let member_records = of(&asked["records"], MEMBER);
        assert!((cost_of_records(&member_records) - field_sum(&member_rows, "cost")).abs() < 1e-5);
        // A member session with two models, one with no price: unpriced, and the cost of the priced model only.
        let model = |name: &str| json!({ "model": name, "tokens": token_value(10, 100, 5, 7) });
        let two = json!([
            { "id": "two", "app": "claude", "title": "docs", "models": [model("claude-test-5"), model("no-price-test")] },
            { "id": "one", "app": "claude", "title": "docs", "models": [model("claude-test-5")] },
        ]);
        let two = of(&usage.report(Period::Hours24, &asking(Vec::new(), two), &title)["sessions"]["rows"], MEMBER);
        assert!(two[0]["cost"].as_f64().unwrap() > 0.0);
        let expected = json!([
            ["two", two[0]["cost"], true, token_value(20, 200, 10, 14)],
            ["one", two[0]["cost"], null, token_value(10, 100, 5, 7)],
        ]);
        assert_eq!(rows(&two, &["id", "cost", "unpriced", "tokens"]), expected);
    });
}

#[test]
fn the_report_keeps_the_50_sessions_with_the_most_cost_and_the_50_with_the_most_tokens_of_each_machine_and_counts_all()
{
    run(async {
        let bench = Bench::new();
        let usage = bench.service_without_ledger();
        let session = |number: i64| {
            let models = json!([{ "model": "free-test", "tokens": token_value(10_000 - number, 0, 0, 0) }]);
            json!({ "id": format!("s{number:03}"), "app": "codex", "title": format!("task {number}"), "models": models })
        };
        let sessions = valid_sessions(&(0..120).map(session).collect());
        let total = (0..120).map(|number| 10_000 - number).sum::<i64>() + 77;
        let records = vec![record("codex", "free-test", hour_of(BASE) - HOUR, tokens(total, 0, 0, 0))];
        let laptop = Member { sessions: sessions.into(), ..member(MEMBER, "laptop", 0, records) };
        let report = report(&usage, "24h", &[laptop]);
        // With no prices every cost is 0, so the cost order is the token order: one list of 50.
        let found = &report["sessions"]["rows"];
        let expected: Value = (0..TOP_SESSIONS).map(|number| json!([MEMBER, format!("s{number:03}")])).collect();
        assert_eq!(rows(found, &["machineId", "id"]), expected);
        assert_eq!(report["sessions"]["counts"], json!({ MEMBER: 120 }));
        // The usage of the member's records that no session holds.
        assert_eq!(report["sessions"]["none"][MEMBER]["tokens"], token_value(77, 0, 0, 0));
        let names: Vec<_> = found[0].as_object().unwrap().keys().collect();
        assert_eq!(names, ["machineId", "id", "app", "title", "tokens", "cost", "unpriced"]);
    });
}

#[test]
fn member_sessions_valid_entries_only_and_a_member_that_sends_none_has_all_its_usage_with_no_session() {
    run(async {
        let bench = Bench::new();
        let usage = bench.service_without_ledger();
        let reply = || vec![record("claude", "claude-test-5", hour_of(BASE) - HOUR, tokens(1, 2, 3, 4))];
        let models = json!([{ "model": "claude-test-5", "tokens": token_value(1, 2, 3, 4) }]);
        let sent = json!([{ "id": "docs", "app": "claude", "title": "", "models": models }, { "id": "bad" }]);
        let studio = Member { sessions: valid_sessions(&sent).into(), ..member(OTHER, "studio", 0, reply()) };
        let report = report(&usage, "24h", &[member(MEMBER, "laptop", 0, reply()), studio]);
        // No price table here: the model has no price, so the session is unpriced with cost 0.
        let expected = json!({
            "rows": [{ "machineId": OTHER, "id": "docs", "app": "claude", "title": UNLISTED_SESSION, "tokens": token_value(1, 2, 3, 4), "cost": 0, "unpriced": true }],
            "counts": { OTHER: 1 },
            "none": { MEMBER: { "tokens": token_value(1, 2, 3, 4), "cost": 0 } },
        });
        assert_eq!(js::stringify(&report["sessions"]), js::stringify(&expected));
    });
}

#[test]
fn one_mcode_session_counts_once_in_activity_usage_even_with_a_duplicate_source() {
    run(async {
        let bench = Bench::new();
        let id = "mvs_00000000000000000000000000000001";
        let file = bench.path("mcode/v2/sqlite/runtime-state.sqlite");
        fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
        let database = rusqlite::Connection::open(file).unwrap();
        let table = "create table local_runtime_token_usage (id integer primary key, session_id text, model text, ts integer, input_tokens integer,
            output_tokens integer, reasoning_tokens integer, cache_read_tokens integer, cache_write_tokens integer, cost_usd real, raw text)";
        database.execute(table, []).unwrap();
        for (number, model, at_ms, counts) in [
            (1, "synthetic/model", BASE - 2000, [10, 4, 2, 20, 3]),
            (2, "synthetic/model", BASE - 1000, [5, 1, 0, 0, 0]),
            (3, "synthetic/model", BASE - DAY, [50, 50, 0, 0, 0]),
            (4, "", BASE - 1000, [50, 50, 0, 0, 0]),
            (5, "synthetic/model", BASE - 1000, [0; 5]),
        ] {
            let [input, output, reasoning, read, write] = counts;
            let insert =
                "insert into local_runtime_token_usage values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0.1, 'PRIVATE_RAW')";
            database.execute(insert, (number, id, model, at_ms, input, output, reasoning, read, write)).unwrap();
        }
        bench.add_source("mcode", "mcode", "");
        bench.add_source("mcode", "mcode", "");
        let usage = bench.service_without_ledger();
        usage.refresh().await;
        assert_eq!(usage.stats().mcode_queries, 1);
        let report = report(&usage, "all", &[]);
        let records = rows(&report["records"], &["app", "bucket", "tokens"]);
        let expected = json!([["mcode", 0, token_value(50, 0, 0, 50)], ["mcode", 1, token_value(15, 20, 3, 7)]]);
        assert_eq!(records, expected);
        assert_eq!(rows(&report["sessions"]["rows"], &["app", "id"]), json!([["mcode", id]]));
        assert_eq!(report["sessions"]["counts"], json!({ SELF: 1 }));
        assert!(!js::stringify(&report).contains("PRIVATE_RAW"));
    });
}
