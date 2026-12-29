//! `test/usage-kept-sessions.test.mjs`: the session parts of the last completed scan stay after a release and while a local session works, and the
//! private sessions file gives them to the next engine run before its first scan.

use std::fs;

use asb_core::usage::scan::load_usage_sessions;
use asb_engine::usage::{RELEASE_AFTER_MS, SAVE_INTERVAL_MS};

use super::*;

const FIRST: &str = "00000000-0000-4000-8000-000000000001";
const SECOND: &str = "00000000-0000-4000-8000-000000000002";

fn title(_app: &str, id: &str) -> String {
    let title = match id {
        FIRST => "Made-up plan alpha",
        SECOND => "Made-up plan beta",
        _ => "",
    };
    title.to_owned()
}

fn setup() -> Bench {
    let bench = Bench::new();
    bench.claude(FIRST, &[claude_line(BASE - HOUR, 1, 7), claude_line(BASE - 2 * HOUR, 2, 9)]);
    bench.claude(SECOND, &[claude_line(BASE - 3 * HOUR, 3, 5)]);
    bench
}

fn service(bench: &Bench) -> UsageService {
    UsageService::new(UsageOptions { changes: bench.changes(), ..bench.options() })
}

fn sessions_file(bench: &Bench) -> String {
    bench.path("cache/usage/usage-sessions.json.gz")
}

fn titled(usage: &UsageService) -> Value {
    usage.report(Period::All, &[], &title)
}

/// The local sessions of a report: rows (ID, title, tokens, cost) and the count.
fn local(report: &Value) -> Value {
    let rows = rows(&report["sessions"]["rows"], &["id", "app", "title", "tokens", "cost"]);
    json!({ "rows": rows, "count": report["sessions"]["counts"].get(SELF) })
}

fn ids(report: &Value) -> Vec<String> {
    sorted(&rows(&report["sessions"]["rows"], &["id"]))
}

/// A first engine run: one completed scan (not busy) that saves the sessions file.
async fn first_run(bench: &Bench) -> (UsageService, Value) {
    let usage = service(bench);
    usage.ready().await;
    titled(&usage);
    usage.idle().await;
    usage.prices_idle().await;
    assert_eq!(usage.stats().scans, 1);
    let report = titled(&usage);
    assert_eq!(ids(&report), sorted(&json!([[FIRST], [SECOND]])));
    let before = local(&report);
    (usage, before)
}

#[test]
fn the_session_sums_stay_after_a_release_while_a_local_session_works_in_report_and_local_hourly() {
    run(async {
        let bench = setup();
        let (usage, before) = first_run(&bench).await;
        bench.busy.set(true);
        // The release timer of the last ask fires 2 minutes later: the scan cache leaves memory.
        bench.pass(RELEASE_AFTER_MS).await;
        assert_eq!(usage.stats().releases, 1);
        let after = titled(&usage);
        usage.idle().await;
        assert_eq!(usage.stats().scans, 1);
        assert_eq!(local(&after), before);
        let sessions = usage.local_hourly(Period::All, &title)["sessions"].clone();
        usage.idle().await;
        assert_eq!(usage.stats().scans, 1);
        let models = |tokens: Value| json!([{ "model": "claude-test-5", "tokens": tokens }]);
        let expected = json!([
            { "id": FIRST, "app": "claude", "title": title("", FIRST), "models": models(token_value(20, 2000, 100, 16)) },
            { "id": SECOND, "app": "claude", "title": title("", SECOND), "models": models(token_value(10, 1000, 50, 5)) },
        ]);
        assert_eq!(js::stringify(&sessions), js::stringify(&expected));
        // The private file: mode 0600 in a 0700 folder, with no title, path, or home folder.
        #[cfg(unix)]
        assert_eq!((mode(&sessions_file(&bench)), mode(&bench.path("cache/usage"))), (0o600, 0o700));
        let text = read_gzip(&sessions_file(&bench));
        assert!(text.contains(FIRST) && text.contains(SECOND));
        for secret in ["title", "/", "\\", "Made-up"] {
            assert!(!text.contains(secret), "{secret}");
        }
    });
}

#[test]
fn a_new_engine_run_gives_the_saved_sessions_before_its_first_scan_with_no_scan_and_no_scan_cache() {
    run(async {
        let bench = setup();
        let (first, before) = first_run(&bench).await;
        first.stop().await;
        bench.busy.set(true);
        let second = service(&bench);
        second.ready().await;
        titled(&second);
        // The first report starts the price load; the next one has the prices.
        second.prices_idle().await;
        let report = titled(&second);
        second.idle().await;
        assert_eq!(local(&report), before);
        // The parts of the scan cache: none, so the cache file was not loaded.
        let stats = second.stats();
        assert_eq!((stats.scans, stats.bytes_read, stats.parts), (0, 0, 0));
        second.stop().await;
        // Not busy: a report starts the first scan, and the report made before the scan completes has all saved sessions.
        bench.busy.set(false);
        let third = service(&bench);
        third.ready().await;
        let during = titled(&third);
        assert_eq!(during["scan"]["complete"], false);
        let without_cost = |local: Value| {
            local["rows"].as_array().unwrap().iter().map(|row| json!(row.as_array().unwrap()[..4])).collect::<Value>()
        };
        assert_eq!(sorted(&without_cost(local(&during))), sorted(&without_cost(before.clone())));
        third.idle().await;
        third.prices_idle().await;
        assert_eq!(third.stats().scans, 1);
        assert_eq!(local(&titled(&third)), before);
    });
}

#[test]
fn a_sessions_file_that_is_not_valid_gives_no_sessions_and_no_error_and_the_next_scan_makes_it_valid_again() {
    for scenario in ["damaged", "other version", "one invalid part"] {
        run(async {
            let bench = setup();
            let (first, before) = first_run(&bench).await;
            first.stop().await;
            let file = sessions_file(&bench);
            let mut document = js::parse(&read_gzip(&file)).unwrap();
            assert_eq!(document["version"], 1);
            match scenario {
                "damaged" => write_private(&file, b"not gzip"),
                "other version" => {
                    document["version"] = 2.into();
                    write_gzip(&file, &js::stringify(&document));
                }
                _ => {
                    document["parts"][0][3] = (-1).into();
                    write_gzip(&file, &js::stringify(&document));
                }
            }
            assert_eq!(load_usage_sessions(&file, Platform::CURRENT), None);
            bench.busy.set(true);
            let usage = service(&bench);
            usage.ready().await;
            let report = titled(&usage);
            usage.idle().await;
            assert_eq!(usage.stats().scans, 0);
            assert_eq!(report["sessions"]["rows"], json!([]));
            bench.busy.set(false);
            titled(&usage);
            usage.idle().await;
            usage.prices_idle().await;
            assert_eq!(usage.stats().scans, 1);
            assert_eq!(local(&titled(&usage)), before);
            let parts = load_usage_sessions(&file, Platform::CURRENT).unwrap();
            let mut sessions: Vec<_> = parts.iter().map(|part| part.session.as_deref().unwrap()).collect();
            sessions.sort_unstable();
            assert_eq!(sessions, [FIRST, FIRST, SECOND], "{scenario}");
        });
    }
}

#[test]
fn a_removed_transcript_leaves_the_sessions_after_the_next_scan_and_the_saved_file_does_not_hold_its_id() {
    run(async {
        let bench = setup();
        let (usage, _) = first_run(&bench).await;
        bench.remove_claude(SECOND);
        bench.move_clock(SAVE_INTERVAL_MS);
        usage.refresh().await;
        assert_eq!(ids(&titled(&usage)), sorted(&json!([[FIRST]])));
        let text = read_gzip(&sessions_file(&bench));
        assert!(text.contains(FIRST) && !text.contains(SECOND));
    });
}

#[test]
fn a_failed_save_of_the_sessions_file_logs_one_line_and_the_engine_continues_with_its_sessions() {
    run(async {
        let bench = setup();
        // A folder in the place of the file: the rename fails.
        fs::create_dir_all(sessions_file(&bench)).unwrap();
        let usage = service(&bench);
        usage.ready().await;
        titled(&usage);
        usage.idle().await;
        assert_eq!(usage.stats().scans, 1);
        let line = "ASB cannot save its usage sessions. It keeps the old file.";
        // The save with the cache fails, and the one for a missing file after it.
        assert_eq!(bench.take_logs(), [line, line]);
        assert_eq!(ids(&titled(&usage)), sorted(&json!([[FIRST], [SECOND]])));
    });
}

type Turns = (tokio::sync::mpsc::UnboundedSender<()>, std::sync::mpsc::Receiver<()>);
/// Where a scan with `turn_yield_timers` waits.
static TURNS: std::sync::Mutex<Option<Turns>> = std::sync::Mutex::new(None);

/// The scan stops at each pause until the test lets it go on.
fn turn_yield_timers() -> YieldTimers<'static> {
    let clock = |step: f64| {
        let time = Cell::new(0.0);
        Box::new(move || time.replace(time.get() + step)) as Box<dyn Fn() -> f64>
    };
    let wait = |_| {
        if let Some((paused, go_on)) = &*TURNS.lock().unwrap() {
            paused.send(()).unwrap();
            go_on.recv().unwrap();
        }
    };
    YieldTimers { now_ms: clock(1000.0), cpu_ms: clock(100.0), sleep_ms: Box::new(wait) }
}

/// No baseline test: 1.26.0 sets the session of a file before it reads the file.
#[test]
fn a_report_during_the_read_of_a_grown_file_has_its_old_records_with_their_session() {
    run(async {
        let bench = Bench::new();
        let lines = [claude_line(BASE - HOUR, 1, 7), claude_line(BASE - 2 * HOUR, 2, 9)];
        bench.claude(FIRST, &lines[..1]);
        let first = service(&bench);
        first.refresh().await;
        first.stop().await;
        // An older ASB had no such file.
        fs::remove_file(sessions_file(&bench)).unwrap();
        bench.claude(FIRST, &lines);
        let (paused, mut pauses) = tokio::sync::mpsc::unbounded_channel();
        let (go_on, turns) = std::sync::mpsc::channel();
        *TURNS.lock().unwrap() = Some((paused, turns));
        let options = UsageOptions { changes: bench.changes(), yield_timers: turn_yield_timers, ..bench.options() };
        let usage = UsageService::new(options);
        usage.ready().await;
        titled(&usage);
        let mut in_file = 0;
        loop {
            tokio::select! {
                biased;
                Some(()) = pauses.recv() => {}
                () = usage.idle() => break,
            }
            // The steps of the scan are in their queue already.
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            let report = titled(&usage);
            if report["scan"] == json!({ "complete": false, "files": 1, "scannedFiles": 0 }) {
                in_file += 1;
                assert_eq!(ids(&report), sorted(&json!([[FIRST]])));
                assert_eq!(report["sessions"]["rows"][0]["tokens"], token_value(10, 1000, 50, 7));
            }
            go_on.send(()).unwrap();
        }
        assert!(in_file > 0);
        assert_eq!(titled(&usage)["sessions"]["rows"][0]["tokens"], token_value(20, 2000, 100, 16));
    });
}
