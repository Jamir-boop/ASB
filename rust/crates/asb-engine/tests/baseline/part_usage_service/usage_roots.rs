//! `test/usage-roots.test.mjs`.

use std::fs;

use super::*;

const SECRET: &str = "SECRET-TEXT-1234";

fn grok() -> String {
    let usage = json!({ "inputTokens": 9, "outputTokens": 3 });
    let update = json!({ "sessionUpdate": "turn_completed", "prompt_id": "p-test", "usage": usage, "text": SECRET });
    js::stringify(&json!({ "timestamp": BASE - 60_000, "params": { "sessionId": "s-test", "update": update } }))
}

fn pi() -> String {
    let usage = json!({ "input": 4, "output": 2 });
    let message =
        json!({ "role": "assistant", "provider": "test", "model": "mimo-test", "usage": usage, "text": SECRET });
    js::stringify(&json!({ "type": "message", "id": "p-test", "timestamp": iso(BASE - 60_000), "message": message }))
}

fn apps(records: &Value) -> Vec<String> {
    sorted(&rows(records, &["app"]))
}

#[test]
fn default_grok_and_pi_roots_exact_grok_file_name_and_archived_codex_usage() {
    run(async {
        let bench = Bench::new();
        bench.write(".grok/sessions/a/updates.jsonl", &[grok()]);
        bench.write(".grok/sessions/a/chat_history.jsonl", &[grok()]);
        bench.write(".pi/agent/sessions/x.jsonl", &[pi()]);
        bench.write("codex/archived_sessions/old.jsonl", &[codex_rollout(BASE - 60_000, 5, 0, 2)]);
        bench.add_source("codex", "codex", "");
        bench.add_source("codex", "codex", "");
        let usage = bench.service();
        usage.refresh().await;
        let members = [member("member", "", 0, vec![record("pi", "mimo-v2.6-pro", BASE - HOUR, tokens(1, 0, 0, 1))])];
        let report = report(&usage, "7d", &members);
        assert_eq!(report["scan"]["files"], 3);
        assert_eq!(apps(&of(&report["records"], SELF)), sorted(&json!([["codex"], ["grok"], ["pi"]])));
        let expected = json!([
            ["codex", "OpenAI", token_value(5, 0, 0, 2)],
            ["grok", "xAI", token_value(9, 0, 0, 3)],
            ["pi", "Xiaomi MiMo", token_value(4, 0, 0, 2)],
            ["pi", "Xiaomi MiMo", token_value(1, 0, 0, 1)],
        ]);
        assert_eq!(rows(&report["records"], &["app", "maker", "tokens"]), expected);
        for row in report["records"].as_array().unwrap() {
            let names: Vec<_> = row.as_object().unwrap().keys().collect();
            assert_eq!(names, ["machineId", "app", "model", "maker", "bucket", "tokens", "cost"]);
        }
    });
}

#[test]
fn environment_roots_expand_home_and_the_explicit_pi_session_directory_wins() {
    run(async {
        let bench = Bench::new();
        let service = |env: &[(&str, &str)]| {
            let env = env.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
            UsageService::new(UsageOptions { env, ..bench.options() })
        };
        bench.write("grok-custom/sessions/a/updates.jsonl", &[grok()]);
        bench.write("pi-agent/sessions/a.jsonl", &[pi()]);
        let from_agent = service(&[("GROK_HOME", " ~/grok-custom "), ("PI_CODING_AGENT_DIR", "~/pi-agent")]);
        from_agent.refresh().await;
        assert_eq!(apps(&hourly(&from_agent, "24h")["usage"]), sorted(&json!([["grok"], ["pi"]])));
        fs::remove_file(bench.ledger_file()).unwrap();
        bench.write("pi-explicit/x.jsonl", &[pi()]);
        let explicit =
            service(&[("PI_CODING_AGENT_DIR", "~/missing"), ("PI_CODING_AGENT_SESSION_DIR", " ~/pi-explicit ")]);
        explicit.refresh().await;
        let hours = rows(&hourly(&explicit, "24h")["usage"], &["app", "tokens"]);
        assert_eq!(hours, json!([["pi", token_value(4, 0, 0, 2)]]));
    });
}

#[test]
fn scan_cache_and_report_never_retain_message_text_or_transcript_paths() {
    run(async {
        let bench = Bench::new();
        bench.write(".grok/sessions/a/updates.jsonl", &[grok()]);
        bench.write(".pi/agent/sessions/x.jsonl", &[pi()]);
        bench.add_source("opencode", "opencode", "");
        let data = json!({ "model": "grok-test", "tokens": { "input": 3 }, "text": SECRET });
        write_open_code(&bench.path("opencode/opencode.db"), &[("m-test", "s", BASE - 60_000, data)]);
        let usage = bench.service();
        usage.refresh().await;
        let report = report(&usage, "7d", &[]);
        assert_eq!(length(&report["records"]), 3);
        for text in [read_gzip(&bench.path("cache/usage/usage-cache.json.gz")), js::stringify(&report)] {
            assert!(!text.contains(SECRET) && !text.contains(bench.root.path().to_str().unwrap()));
        }
    });
}

#[test]
fn open_code_refresh_detects_new_and_changed_named_databases_and_keeps_the_usage_of_a_removed_one() {
    run(async {
        let bench = Bench::new();
        bench.add_source("opencode", "opencode", "");
        fs::create_dir(bench.path("opencode")).unwrap();
        let usage = bench.service();
        let hours = async || {
            usage.refresh().await;
            rows(&hourly(&usage, "24h")["usage"], &["tokens"])
        };
        assert_eq!(hours().await, json!([]));
        // A changed folder is read again at most once a minute.
        bench.move_clock(60_000);
        let file = bench.path("opencode/opencode-beta.db");
        let database = rusqlite::Connection::open(&file).unwrap();
        let start =
            "pragma journal_mode = WAL; pragma wal_autocheckpoint = 0; create table message (id text, data text)";
        database.execute_batch(start).unwrap();
        let time = json!({ "created": BASE - 60_000 });
        let data = json!({ "role": "assistant", "modelID": "grok-test", "time": time, "tokens": { "input": 1 } });
        let insert = |id: &str| {
            database.execute("insert into message values (?1, ?2)", (id, js::stringify(&data))).unwrap();
        };
        insert("m1");
        assert_eq!(hours().await, json!([[token_value(1, 0, 0, 0)]]));
        let pages = usage.stats().open_code_pages;
        assert!(pages > 0);
        assert_eq!(hours().await, json!([[token_value(1, 0, 0, 0)]]));
        assert_eq!(usage.stats().open_code_pages, pages);
        insert("m2");
        bench.move_clock(60_000);
        assert_eq!(hours().await, json!([[token_value(2, 0, 0, 0)]]));
        drop(database);
        fs::remove_file(&file).unwrap();
        bench.move_clock(60_000);
        assert_eq!(hours().await, json!([[token_value(2, 0, 0, 0)]]));
    });
}
