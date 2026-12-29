//! `test/usage-ledger.test.mjs`, the background refresh, the release of the scan cache, and the scans that a request starts.

use asb_engine::usage::{LEDGER_FIRST_MS, LEDGER_REFRESH_MS, LocalFuture, RELEASE_AFTER_MS};

use super::*;

const MINUTE: i64 = 60_000;

#[test]
fn the_background_refresh_scans_after_ten_minutes_then_each_hour_frees_the_scan_cache_when_nobody_asks_and_stops_cleanly()
 {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7), claude_line(BASE - 3 * DAY, 2, 9)]);
        let usage = bench.service();
        let expected = UsageService::new(UsageOptions {
            ledger_file: None,
            cache_dir: bench.path("expected-cache"),
            ..bench.options()
        });
        usage.start();
        usage.start();
        bench.pass(LEDGER_FIRST_MS - 10).await;
        assert_eq!(usage.stats().scans, 0);
        bench.pass(10).await;
        let stats = usage.stats();
        assert_eq!((stats.scans, stats.releases, stats.ledger_saves), (1, 1, 1));
        assert_eq!(bench.fetches.get(), 0);
        // The ledger alone gives the same totals right away, and again after the scan reads the cache.
        load(&expected).await;
        let reference = sums(&report(&expected, "all", &[]), SELF);
        // A report more than `refresh_ms` after the last scan starts a new one.
        bench.move_clock(10_000);
        let right = report(&usage, "all", &[]);
        assert_eq!(usage.stats().scans, 1);
        assert_eq!(sums(&right, SELF), reference);
        usage.idle().await;
        assert_eq!(usage.stats().scans, 2);
        assert_eq!(sums(&report(&usage, "all", &[]), SELF), reference);
        // An ask in the last 2 minutes keeps the cache.
        bench.pass(MINUTE).await;
        assert_eq!(usage.stats().releases, 1);
        bench.pass(LEDGER_REFRESH_MS - 2 * MINUTE - 1000).await;
        assert_eq!((usage.stats().scans, usage.stats().releases), (2, 2));
        hourly(&usage, "24h");
        usage.idle().await;
        bench.pass(MINUTE + 1000).await;
        assert_eq!((usage.stats().scans, usage.stats().releases), (4, 2));
        bench.pass(LEDGER_REFRESH_MS).await;
        assert_eq!((usage.stats().scans, usage.stats().releases), (5, 4));
        // `stop` clears the timer and saves the growth that waits for the five-minute interval.
        bench.claude("b", &[claude_line(BASE - 2 * HOUR, 3, 1)]);
        usage.refresh().await;
        let saves = usage.stats().ledger_saves;
        bench.claude("c", &[claude_line(BASE - 4 * HOUR, 4, 1)]);
        usage.refresh().await;
        assert_eq!(usage.stats().ledger_saves, saves);
        usage.stop().await;
        let stats = usage.stats();
        assert_eq!(stats.ledger_saves, saves + 1);
        usage.start();
        bench.pass(3 * LEDGER_REFRESH_MS).await;
        assert_eq!(usage.stats(), stats);
    });
}

/// A service whose first tick waits, because a local session works.
async fn waiting(bench: &Bench) -> UsageService {
    bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
    bench.busy.set(true);
    let usage = bench.service();
    usage.start();
    bench.pass(LEDGER_FIRST_MS).await;
    assert_eq!(usage.stats().scans, 0);
    usage
}

/// After the scan of the tick, the next due tick has its own full waiting limit.
async fn check_next_tick(bench: &Bench, usage: &UsageService) {
    assert_eq!((usage.stats().scans, bench.fetches.get()), (1, 0));
    bench.busy.set(true);
    bench.pass(LEDGER_REFRESH_MS).await;
    assert_eq!(usage.stats().scans, 1);
    bench.pass(58 * MINUTE).await;
    assert_eq!(usage.stats().scans, 1);
    bench.busy.set(false);
    bench.pass(MINUTE).await;
    assert_eq!(usage.stats().scans, 2);
}

#[test]
fn a_busy_ledger_tick_waits_idle() {
    run(async {
        let bench = Bench::new();
        let usage = waiting(&bench).await;
        bench.pass(MINUTE).await;
        assert_eq!(usage.stats().scans, 0);
        bench.busy.set(false);
        bench.pass(MINUTE).await;
        check_next_tick(&bench, &usage).await;
    });
}

#[test]
fn a_busy_ledger_tick_waits_maximum_wait() {
    run(async {
        let bench = Bench::new();
        let usage = waiting(&bench).await;
        for _ in 1..60 {
            bench.pass(MINUTE).await;
            assert_eq!(usage.stats().scans, 0);
        }
        bench.pass(MINUTE).await;
        check_next_tick(&bench, &usage).await;
    });
}

#[test]
fn a_busy_ledger_tick_waits_stop() {
    run(async {
        let bench = Bench::new();
        let usage = waiting(&bench).await;
        usage.stop().await;
        bench.busy.set(false);
        bench.pass(2 * LEDGER_REFRESH_MS).await;
        assert_eq!(usage.stats().scans, 0);
    });
}

#[test]
fn a_busy_ledger_tick_waits_report_local_hourly_export_all() {
    for request in ["report", "localHourly", "exportAll"] {
        run(async {
            let bench = Bench::new();
            let usage = waiting(&bench).await;
            match request {
                "report" => drop(report(&usage, "all", &[])),
                "localHourly" => drop(hourly(&usage, "all")),
                _ => drop(export(&usage, &[]).await),
            }
            usage.idle().await;
            assert_eq!(usage.stats().scans, 1, "{request}");
            // The tick still waits.
            bench.pass(MINUTE).await;
            assert_eq!(usage.stats().scans, 1, "{request}");
            bench.busy.set(false);
            bench.pass(MINUTE).await;
            assert_eq!(usage.stats().scans, 2, "{request}");
        });
    }
}

#[test]
fn a_busy_ledger_tick_waits_import_all() {
    run(async {
        let bench = Bench::new();
        let usage = waiting(&bench).await;
        // Imports merge the ledger at once, without starting a transcript scan.
        let retired = json!([{ "machineId": OTHER, "name": "retired", "records": [] }]);
        usage.import_all(export_file(bench.now(), retired)).await.unwrap();
        assert_eq!((usage.stats().scans, usage.stats().ledger_saves), (0, 1));
        bench.busy.set(false);
        bench.pass(MINUTE).await;
        assert_eq!(usage.stats().scans, 1);
    });
}

#[test]
fn the_scan_cache_goes_2_minutes_after_the_last_usage_request_saved_when_it_changed_never_during_a_scan() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let usage = bench.service();
        hourly(&usage, "all");
        usage.idle().await;
        // A grown file within the save interval leaves the cache changed and not saved.
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7), claude_line(BASE - 2 * HOUR, 2, 5)]);
        bench.pass(10_000).await;
        usage.refresh().await;
        let saves = usage.stats().saves;
        let before = hourly(&usage, "all")["usage"].clone();
        assert_eq!(length(&before), 2);
        usage.idle().await;
        // An ask 1 minute later moves the release to 3 minutes after the first ask.
        bench.pass(MINUTE).await;
        hourly(&usage, "all");
        usage.idle().await;
        bench.pass(RELEASE_AFTER_MS - 10).await;
        assert_eq!(usage.stats().releases, 0);
        bench.pass(10).await;
        assert_eq!((usage.stats().releases, usage.stats().saves), (1, saves + 1));
        // The ledger shows the same totals at once; a new scan reads the cache file again, not the transcripts.
        let read = usage.stats().bytes_read;
        assert_eq!(hourly(&usage, "all")["usage"], before);
        usage.idle().await;
        assert_eq!(usage.stats().bytes_read, read);
        assert_eq!(hourly(&usage, "all")["usage"], before);
        usage.stop().await;
    });
    // A release time during a scan waits for the scan to end.
    run(async {
        let bench = Bench::new();
        let (open, gate) = tokio::sync::watch::channel(true);
        let read_sources = move || {
            let mut gate = gate.clone();
            Box::pin(async move {
                gate.wait_for(|is_open| *is_open).await.unwrap();
                Ok(Vec::new())
            }) as LocalFuture<_>
        };
        let usage = UsageService::new(UsageOptions { read_sources: Rc::new(read_sources), ..bench.options() });
        usage.refresh().await;
        bench.pass(10_000).await;
        open.send(false).unwrap();
        hourly(&usage, "all");
        bench.pass(2 * RELEASE_AFTER_MS).await;
        assert_eq!((usage.stats().scans, usage.stats().releases), (1, 0));
        open.send(true).unwrap();
        settle().await;
        assert_eq!((usage.stats().scans, usage.stats().releases), (2, 1));
        // `stop` leaves no release timer.
        hourly(&usage, "all");
        usage.idle().await;
        usage.stop().await;
        bench.pass(2 * RELEASE_AFTER_MS).await;
        assert_eq!(usage.stats().releases, 1);
    });
}

#[test]
fn the_background_refresh_keeps_the_usage_of_the_online_members_each_hour_and_a_failing_group_changes_nothing() {
    run(async {
        let bench = Bench::new();
        let hour = hour_of(BASE - 2 * HOUR);
        let replies = Rc::new(RefCell::new(vec![member(
            MEMBER,
            "engine-b",
            BASE - 1000,
            vec![record("codex", "gpt-test-1", hour, tokens(1, 2, 3, 4))],
        )]));
        let calls = Rc::new(Cell::new(0));
        let members = {
            let (replies, calls) = (Rc::clone(&replies), Rc::clone(&calls));
            Rc::new(move || {
                calls.set(calls.get() + 1);
                let replies = replies.borrow().clone();
                Box::pin(async move { replies }) as LocalFuture<_>
            })
        };
        let usage = UsageService::new(UsageOptions { members: Some(members.clone()), ..bench.options() });
        usage.start();
        bench.pass(LEDGER_FIRST_MS).await;
        assert_eq!(calls.get(), 1);
        let machines = || read_json(&bench.ledger_file())["machines"].clone();
        let records = json!([[hour, "codex", "gpt-test-1", 1, 2, 3, 4]]);
        let saved =
            json!([{ "machineId": MEMBER, "name": "engine-b", "exportedAtMs": BASE - 1000, "records": records }]);
        assert_eq!(machines(), saved);
        let grown = vec![
            record("codex", "gpt-test-1", hour, tokens(5, 2, 3, 4)),
            record("codex", "gpt-test-1", hour + HOUR, tokens(0, 0, 0, 9)),
        ];
        *replies.borrow_mut() = vec![member(MEMBER, "engine-b", BASE + HOUR, grown)];
        bench.pass(LEDGER_REFRESH_MS).await;
        assert_eq!(calls.get(), 2);
        let records =
            json!([[hour, "codex", "gpt-test-1", 5, 2, 3, 4], [hour + HOUR, "codex", "gpt-test-1", 0, 0, 0, 9]]);
        let saved =
            json!([{ "machineId": MEMBER, "name": "engine-b", "exportedAtMs": BASE + HOUR, "records": records }]);
        assert_eq!(machines(), saved);
        // A group that fails gives no members.
        replies.borrow_mut().clear();
        bench.pass(LEDGER_REFRESH_MS).await;
        assert_eq!(calls.get(), 3);
        assert_eq!(machines(), saved);
        bench.pass(LEDGER_REFRESH_MS).await;
        assert_eq!(calls.get(), 4);
        usage.stop().await;
        let without_ledger =
            UsageService::new(UsageOptions { members: Some(members), ledger_file: None, ..bench.options() });
        without_ledger.start();
        bench.pass(3 * LEDGER_REFRESH_MS).await;
        assert_eq!((calls.get(), without_ledger.stats().scans), (4, 0));
    });
}

#[test]
fn background_scans_and_exports_never_download_prices_only_report_does() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let usage = bench.service();
        usage.start();
        bench.pass(LEDGER_FIRST_MS).await;
        export(&usage, &[]).await;
        hourly(&usage, "all");
        usage.idle().await;
        assert_eq!((usage.stats().scans, bench.fetches.get()), (2, 0));
        report(&usage, "all", &[]);
        usage.prices_idle().await;
        assert_eq!(bench.fetches.get(), 1);
    });
}

#[test]
fn stop_does_not_wait_for_a_scan_that_has_not_read_its_files() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let usage = bench.service();
        tokio::join!(biased; usage.refresh(), usage.stop());
        assert_eq!(usage.stats().scans, 0);
        assert_eq!(length(&read_json(&bench.ledger_file())["self"]["records"]), 0);
    });
}

#[test]
fn ledger_requests_use_saved_totals_while_busy() {
    for method in ["report", "localHourly"] {
        run(async {
            let bench = Bench::new();
            let service = || UsageService::new(UsageOptions { changes: bench.changes(), ..bench.options() });
            bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
            let usage = service();
            usage.ready().await;
            load(&usage).await;
            bench.busy.set(true);
            bench.changes.set(1);
            bench.move_clock(LEDGER_REFRESH_MS);
            bench.remove_claude("a");
            let check = |usage: &UsageService| {
                let (reply, records) = match method {
                    "report" => (report(usage, "all", &[]), "records"),
                    _ => (hourly(usage, "all"), "usage"),
                };
                assert_eq!(reply["scan"]["complete"], true);
                assert_eq!(output_sum(&reply[records]), 7);
            };
            check(&usage);
            usage.idle().await;
            assert_eq!(usage.stats().scans, 1);
            usage.stop().await;
            let restarted = service();
            restarted.ready().await;
            check(&restarted);
            restarted.idle().await;
            assert_eq!((restarted.stats().scans, restarted.stats().bytes_read), (0, 0));
        });
    }
}

#[test]
fn a_busy_new_install_scans_on_its_first_ledger_request() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        bench.busy.set(true);
        let usage = UsageService::new(UsageOptions { changes: bench.changes(), ..bench.options() });
        usage.ready().await;
        assert_eq!(report(&usage, "all", &[])["scan"]["complete"], false);
        usage.idle().await;
        assert_eq!(usage.stats().scans, 1);
        assert_eq!(output_sum(&hourly(&usage, "all")["usage"]), 7);
    });
}

#[test]
fn idle_ledger_requests_scan_only_for_local_changes_or_5_minutes_since_scan_start_with_the_10_second_limit() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let usage = UsageService::new(UsageOptions { changes: bench.changes(), ..bench.options() });
        usage.ready().await;
        report(&usage, "all", &[]);
        usage.idle().await;
        // The milliseconds that pass, the new number of the changes, and the scans after a request.
        let steps = [(10_000, 0, 1), (0, 1, 2), (0, 2, 2), (10_000, 2, 3), (5 * MINUTE - 1, 2, 3), (1, 2, 4)];
        for (ms, changes, scans) in steps {
            bench.move_clock(ms);
            bench.changes.set(changes);
            report(&usage, "all", &[]);
            hourly(&usage, "all");
            usage.idle().await;
            assert_eq!(usage.stats().scans, scans, "{ms} {changes}");
        }
    });
}

#[test]
fn ledger_requests_without_changes_keep_the_10_second_refresh_rule() {
    run(async {
        let bench = Bench::new();
        bench.busy.set(true);
        let usage = bench.service();
        usage.refresh().await;
        for (ms, scans) in [(9999, 1), (1, 2), (10_000, 3)] {
            bench.move_clock(ms);
            report(&usage, "all", &[]);
            usage.idle().await;
            assert_eq!(usage.stats().scans, scans);
        }
    });
}

#[test]
fn the_ledger_tick_and_export_still_scan_while_request_scans_are_gated() {
    run(async {
        let bench = Bench::new();
        let usage = UsageService::new(UsageOptions { changes: bench.changes(), ..bench.options() });
        usage.ready().await;
        usage.refresh().await;
        usage.start();
        bench.pass(LEDGER_FIRST_MS).await;
        assert_eq!(usage.stats().scans, 2);
        export(&usage, &[]).await;
        assert_eq!(usage.stats().scans, 3);
    });
}

/// Its `read_sources` waits while the gate is closed, so a test decides when a scan ends.
fn gated(bench: &Bench) -> (tokio::sync::watch::Sender<bool>, UsageService) {
    let (open, gate) = tokio::sync::watch::channel(true);
    let sources = Rc::clone(&bench.sources);
    let read_sources = move || {
        let (mut gate, sources) = (gate.clone(), sources.borrow().clone());
        Box::pin(async move {
            gate.wait_for(|is_open| *is_open).await.unwrap();
            Ok(sources)
        }) as LocalFuture<_>
    };
    let usage = UsageService::new(UsageOptions { read_sources: Rc::new(read_sources), ..bench.options() });
    (open, usage)
}

/// No baseline test: these callers wait for one promise there.
#[test]
fn the_callers_that_wait_for_one_scan_go_on_in_the_order_of_their_calls() {
    run(async {
        let bench = Bench::new();
        let (open, usage) = gated(&bench);
        open.send(false).unwrap();
        let order: Rc<RefCell<Vec<usize>>> = Rc::default();
        for caller in 0..40 {
            let (usage, order) = (usage.clone(), Rc::clone(&order));
            tokio::task::spawn_local(async move {
                usage.refresh().await;
                order.borrow_mut().push(caller);
            });
        }
        settle().await;
        assert!(order.borrow().is_empty());
        open.send(true).unwrap();
        settle().await;
        assert_eq!(*order.borrow(), (0..40).collect::<Vec<_>>());
        assert_eq!(usage.stats().scans, 1);
    });
}

/// No baseline test: the export asks again after its scan, before the release looks at the time of the last request.
#[test]
fn an_export_that_waits_for_a_long_scan_keeps_the_scan_cache() {
    run(async {
        let bench = Bench::new();
        bench.claude("a", &[claude_line(BASE - HOUR, 1, 7)]);
        let (open, usage) = gated(&bench);
        usage.refresh().await;
        for _ in 0..12 {
            open.send(false).unwrap();
            let waiting = usage.clone();
            let export = tokio::task::spawn_local(async move { export(&waiting, &[]).await });
            settle().await;
            bench.pass(RELEASE_AFTER_MS).await;
            open.send(true).unwrap();
            assert_eq!(length(&export.await.unwrap()["machines"]), 1);
            settle().await;
            assert_eq!(usage.stats().releases, 0);
        }
        bench.pass(RELEASE_AFTER_MS).await;
        assert_eq!(usage.stats().releases, 1);
    });
}

/// No baseline test: 1.26.0 reads the document in the call itself, so the newest call gives the name. Each import is a task of its own, as in
/// the server, and none of them fails when the ledger loads during the imports.
#[test]
fn two_imports_of_one_machine_in_one_moment_go_into_the_ledger_in_the_order_of_their_calls() {
    run(async {
        let document = |name: &str, count: i64| {
            let hour = |number: i64| json!([hour_of(BASE) - number * HOUR, "codex", "gpt-test-1", 1, 0, 0, 1]);
            let records: Vec<_> = (1..=count).map(hour).collect();
            export_file(BASE, json!([{ "machineId": OTHER, "name": name, "records": records }]))
        };
        for count in [4000, 1, 4000] {
            let bench = Bench::new();
            let usage = bench.service();
            let import = |name, count| {
                let (usage, document) = (usage.clone(), document(name, count));
                tokio::task::spawn_local(async move { usage.import_all(document).await })
            };
            let imports = [import("Laptop", count), import("Desk", 4001 - count)];
            for import in imports {
                let reply = import.await.unwrap();
                assert!(reply.is_ok(), "{reply:?}");
            }
            assert_eq!(report(&usage, "all", &[])["machines"][1]["name"], "Desk");
        }
    });
}
