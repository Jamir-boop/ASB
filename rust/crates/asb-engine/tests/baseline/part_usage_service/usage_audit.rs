//! `test/usage-audit.test.mjs`.

use std::fs;

use asb_core::usage::report::Machine;
use asb_engine::HttpError;

use super::*;

const LAST_HOUR: i64 = BASE - 30 * 60_000 - HOUR;

fn row(uncached: i64, cache_read: i64, cache_write: i64, output: i64) -> Value {
    json!([LAST_HOUR, "codex", "gpt-test-1", uncached, cache_read, cache_write, output])
}

fn machine_file(at_ms: i64, machine_id: &str, name: &str, records: Value) -> Value {
    export_file(at_ms, json!([{ "machineId": machine_id, "name": name, "records": records }]))
}

fn named(bench: &Bench, name: &'static str) -> UsageService {
    let machine = move || Machine { machine_id: SELF.into(), name: name.into() };
    UsageService::new(UsageOptions { machine: Rc::new(machine), ..bench.options() })
}

fn save_error() -> HttpError {
    HttpError::new(500, "ASB could not save the usage ledger. Keep the export file and try again.").exposed()
}

#[test]
fn a_rejoined_member_counts_once_and_caches_its_original_reply_list() {
    run(async {
        let bench = Bench::new();
        let usage = named(&bench, "desk");
        usage.import_all(machine_file(BASE, OTHER, "Laptop", json!([row(1000, 0, 0, 100)]))).await.unwrap();
        usage.refresh().await;
        let members =
            [member(MEMBER, "laptop", 0, vec![record("codex", "gpt-test-1", LAST_HOUR, tokens(1000, 0, 0, 100))])];
        let all = report(&usage, "all", &members);
        assert_eq!(rows(&all["records"], &["tokens"]), json!([[token_value(1000, 0, 0, 100)]]));
        assert_eq!(rows(&all["machines"], &["name", "state"]), json!([["desk", "local"], ["laptop", "online"]]));
        assert_eq!(usage.stats().member_builds, 1);
        report(&usage, "all", &members);
        assert_eq!(usage.stats().member_builds, 1);
        assert_eq!(length(&export(&usage, &members).await["machines"]), 2);
        usage.import_all(machine_file(BASE, OTHER, "Laptop", json!([row(1200, 0, 0, 100)]))).await.unwrap();
        assert_eq!(report(&usage, "all", &members)["records"][0]["tokens"]["uncached"], 1200);
        assert_eq!(usage.stats().member_builds, 2);
    });
}

#[test]
fn imported_only_identities_merge_by_max_and_select_newest_export_then_larger_id() {
    run(async {
        let bench = Bench::new();
        let usage = named(&bench, "desk");
        usage.import_all(machine_file(BASE - 2000, MEMBER, "Laptop", json!([row(1000, 2, 0, 100)]))).await.unwrap();
        usage.import_all(machine_file(BASE - 1000, OTHER, "laptop", json!([row(900, 0, 3, 110)]))).await.unwrap();
        usage.refresh().await;
        let all = report(&usage, "all", &[]);
        let machine = json!({ "machineId": OTHER, "name": "laptop", "self": false, "state": "offline", "lastReportAtMs": BASE - 1000 });
        assert_eq!(all["machines"].as_array().unwrap()[1..], [machine]);
        assert_eq!(rows(&all["records"], &["tokens"]), json!([[token_value(1000, 2, 3, 110)]]));
        let exported = json!({ "machineId": OTHER, "name": "laptop", "records": [row(1000, 2, 3, 110)] });
        assert_eq!(export(&usage, &[]).await["machines"].as_array().unwrap()[1..], [exported]);
        usage.import_all(machine_file(BASE - 1000, MEMBER, "Laptop", json!([]))).await.unwrap();
        assert_eq!(report(&usage, "all", &[])["machines"][1]["machineId"], OTHER);
    });
}

#[test]
fn two_members_with_different_names_keep_separate_usage() {
    run(async {
        let bench = Bench::new();
        let usage = named(&bench, "desk");
        usage.refresh().await;
        let reply = |uncached: i64| vec![record("codex", "gpt-test-1", LAST_HOUR, tokens(uncached, 0, 0, 0))];
        let members = [member(MEMBER, "member-0", 0, reply(1)), member(OTHER, "member-1", 0, reply(2))];
        let records = rows(&report(&usage, "all", &members)["records"], &["machineId", "tokens"]);
        assert_eq!(records, json!([[MEMBER, token_value(1, 0, 0, 0)], [OTHER, token_value(2, 0, 0, 0)]]));
        let names = rows(&export(&usage, &members).await["machines"], &["name"]);
        assert_eq!(names, json!([["desk"], ["member-0"], ["member-1"]]));
    });
}

#[test]
fn a_codex_archive_race_counts_a_rollout_once_in_each_scan_and_the_saved_ledger() {
    run(async {
        let bench = Bench::new();
        bench.add_source("codex", "codex", "");
        let rollout = [codex_rollout(LAST_HOUR, 1000, 0, 100)];
        let (live, archived) =
            ("codex/sessions/rollout-synthetic.jsonl", "codex/archived_sessions/rollout-synthetic.jsonl");
        bench.write(live, &rollout);
        let usage = bench.service();
        let check = async || {
            usage.refresh().await;
            assert_eq!(rows(&hourly(&usage, "all")["usage"], &["tokens"]), json!([[token_value(1000, 0, 0, 100)]]));
        };
        check().await;
        // The two listings of the scan that runs during the move both have the rollout.
        bench.write(archived, &rollout);
        check().await;
        assert_eq!(hourly(&usage, "all")["scan"]["files"], 1);
        fs::remove_file(bench.path(live)).unwrap();
        check().await;
        usage.flush().await;
        assert_eq!(read_json(&bench.ledger_file())["self"]["records"], json!([row(1000, 0, 0, 100)]));
    });
}

#[test]
fn an_import_of_this_machine_under_an_old_id_before_an_identity_reset_counts_once() {
    run(async {
        let bench = Bench::new();
        let usage = named(&bench, "desk");
        for (id, name) in [(SELF, "desk"), (OTHER, "Desk")] {
            usage.import_all(machine_file(BASE, id, name, json!([row(1000, 0, 0, 0)]))).await.unwrap();
        }
        usage.refresh().await;
        let all = report(&usage, "all", &[]);
        assert_eq!(rows(&all["machines"], &["machineId", "self"]), json!([[SELF, true]]));
        assert_eq!(rows(&all["records"], &["tokens"]), json!([[token_value(1000, 0, 0, 0)]]));
        let machines = json!([{ "machineId": SELF, "name": "desk", "records": [row(1000, 0, 0, 0)] }]);
        assert_eq!(export(&usage, &[]).await["machines"], machines);
    });
}

#[test]
fn a_saved_copy_of_this_machine_under_an_old_id_joins_this_machine_at_the_next_load() {
    run(async {
        let bench = Bench::new();
        let other = named(&bench, "atlas");
        other.import_all(machine_file(BASE, OTHER, "desk", json!([row(1000, 0, 0, 0)]))).await.unwrap();
        other.stop().await;
        let usage = named(&bench, "desk");
        usage.ready().await;
        usage.refresh().await;
        let all = report(&usage, "all", &[]);
        assert_eq!(rows(&all["machines"], &["machineId", "self"]), json!([[SELF, true]]));
        assert_eq!(rows(&all["records"], &["machineId", "tokens"]), json!([[SELF, token_value(1000, 0, 0, 0)]]));
    });
}

#[test]
fn an_import_rejects_when_the_ledger_write_fails_and_a_retry_saves_the_data() {
    run(async {
        let bench = Bench::new();
        let usage = bench.service();
        usage.ready().await;
        // A folder in the place of the file: the rename fails.
        fs::create_dir(bench.ledger_file()).unwrap();
        let input = machine_file(BASE, OTHER, "retired", json!([row(1000, 0, 0, 0)]));
        assert_eq!(usage.import_all(input.clone()).await, Err(save_error()));
        assert_eq!(bench.take_logs(), ["ASB cannot save its usage ledger. It keeps the old file."]);
        fs::remove_dir(bench.ledger_file()).unwrap();
        usage.import_all(input).await.unwrap();
        assert_eq!(read_json(&bench.ledger_file())["machines"][0]["records"], json!([row(1000, 0, 0, 0)]));
    });
}

#[test]
fn an_import_rejects_when_the_ledger_is_blocked() {
    run(async {
        let bench = Bench::new();
        fs::create_dir_all(bench.ledger_file()).unwrap();
        let input = machine_file(BASE, OTHER, "retired", json!([row(1000, 0, 0, 0)]));
        assert_eq!(bench.service().import_all(input).await, Err(save_error()));
        assert!(fs::symlink_metadata(bench.ledger_file()).unwrap().is_dir());
    });
}

#[test]
fn a_busy_open_code_folder_reads_once_until_the_first_scan_after_sixty_seconds() {
    run(async {
        let bench = Bench::new();
        bench.add_source("opencode", "opencode", "");
        let file = bench.path("opencode/opencode.db");
        let data = json!({ "model": "gpt-test-1", "tokens": { "input": 100, "output": 10 } });
        let _database = write_open_code(&file, &[("one", "s", LAST_HOUR, data.clone())]);
        let usage = bench.service();
        let check = async |queries: u64, sum: Value| {
            usage.refresh().await;
            assert_eq!(usage.stats().open_code_queries, queries);
            assert_eq!(rows(&hourly(&usage, "all")["usage"], &["tokens"]), json!([[sum]]));
        };
        check(1, token_value(100, 0, 0, 10)).await;
        write_open_code(&file, &[("two", "s", LAST_HOUR, data)]);
        asb_core::safe_file::set_file_time(&file, BASE + 10_000).unwrap();
        bench.move_clock(59_999);
        check(1, token_value(100, 0, 0, 10)).await;
        bench.move_clock(1);
        check(2, token_value(200, 0, 0, 20)).await;
    });
}
