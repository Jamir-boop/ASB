//! `test/usage-limits.test.mjs`: the Codex tests, without the board rows of part 2A.

use std::fs;

use asb_core::codex::rollout::RolloutReader;
use asb_core::codex::rows::CodexReader;
use asb_core::codex::signals::RolloutSignals;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::support::{THREADS_SCHEMA, append, codex_home, event, jsonl, load, ms, options, parse, read, thread, uuid};
use crate::support::at;

const NOW: &str = "2026-10-07T14:00:00Z";
const DAY_MS: i64 = 24 * 3600 * 1000;

fn now() -> i64 {
    ms(NOW)
}

fn reset_seconds() -> i64 {
    now() / 1000 + 3600
}

fn codex(offset: i64, payload: Value) -> String {
    event(now() + offset, payload)
}

fn window(used_percent: f64, resets_at: i64) -> Value {
    json!({ "used_percent": used_percent, "window_minutes": 300, "resets_at": resets_at })
}

/// A window that resets with the test account.
fn full(used_percent: f64) -> Value {
    window(used_percent, reset_seconds())
}

fn limits(offset: i64, primary: Value, secondary: Value) -> String {
    codex(
        offset,
        json!({ "type": "token_count", "info": { "total_token_usage": { "input_tokens": 10 } },
        "rate_limits": { "limit_id": "codex", "primary": primary, "secondary": secondary, "credits": null } }),
    )
}

fn token_count(offset: i64, primary: Value) -> String {
    limits(offset, primary, window(29.0, reset_seconds() + 100_000))
}

/// A failed turn writes this record. It has no windows.
fn premium(offset: i64) -> String {
    limits(offset, Value::Null, Value::Null)
}

fn started(offset: i64) -> String {
    codex(offset, json!({ "type": "task_started" }))
}

fn complete(offset: i64) -> String {
    codex(offset, json!({ "type": "task_complete", "last_agent_message": null }))
}

fn failed_with(offset: i64, error: Value) -> String {
    codex(offset, json!({ "type": "task_complete", "last_agent_message": null, "error": error }))
}

fn failed(offset: i64) -> String {
    failed_with(offset, json!({ "codex_error_info": "usage_limit_exceeded", "message": "Synthetic error text." }))
}

fn fillers(from: i64) -> impl Iterator<Item = String> {
    (0..20).map(move |index| codex(from + index, json!({ "type": "tool_output", "text": "x".repeat(200) })))
}

/// The reset in seconds.
fn limit_of(lines: &[String]) -> i64 {
    parse(&jsonl(lines)).lifecycle.limit_resets_at_ms as i64 / 1000
}

#[test]
fn codex_gives_a_reset_only_for_a_turn_that_ended_with_the_usage_limit_error() {
    let reset = reset_seconds();
    let stop = |record: String| limit_of(&[started(-9000), record, failed(-7000)]);
    // Accounts with credits keep working past a full window.
    assert_eq!(limit_of(&[started(-9000), token_count(-8000, full(100.0)), complete(-7000)]), 0);
    // Codex stops the turn before a window shows 100 percent, and the failed turn writes a premium record with no windows.
    assert_eq!(limit_of(&[started(-9000), token_count(-8000, full(98.0)), premium(-7100), failed(-7000)]), reset);
    assert_eq!(stop(premium(-7100)), 0);
    // A Pro weekly window gives a reset days away.
    assert_eq!(stop(limits(-8000, window(97.0, reset + 5 * 24 * 3600), Value::Null)), reset + 5 * 24 * 3600);
    // The most-used window wins, and on a tie the later reset wins.
    assert_eq!(stop(limits(-8000, full(92.0), window(95.0, reset + 50))), reset + 50);
    assert_eq!(stop(limits(-8000, window(90.0, reset + 5), window(90.0, reset + 9))), reset + 9);
    // The newest window record wins, also when an older one was fuller.
    let newer = [
        started(-9000),
        token_count(-8500, window(100.0, reset + 900)),
        token_count(-8000, full(95.0)),
        premium(-7500),
        failed(-7000),
    ];
    assert_eq!(limit_of(&newer), reset);
    // A window that resets at or before the stop does not count, so a less-used full window that resets later wins.
    let stop_seconds = (now() - 7000) / 1000;
    assert_eq!(stop(limits(-8000, window(101.0, stop_seconds), full(100.0))), reset);
    assert_eq!(stop(limits(-8000, window(99.0, stop_seconds), full(98.0))), reset);
    // A record far below the refusal level cannot explain the stop, so it gives no days-away reset.
    assert_eq!(stop(limits(-8000, full(40.0), window(60.0, reset + 4 * 24 * 3600))), 0);
    assert_eq!(stop(token_count(-8000, full(89.9))), 0);
    assert_eq!(stop(token_count(-8000, full(90.0))), reset);
    // An error-only retry turn uses the window record of an earlier turn.
    let before = [started(-9000), token_count(-8000, full(97.0))];
    let then = |lines: &[String]| limit_of(&[&before, lines].concat());
    assert_eq!(then(&[complete(-7000), started(-6000), failed(-5900)]), reset);
    // A stop with no known reset, a running turn, a later normal end, and other errors give no limit.
    let unknown = parse(&jsonl(&[started(-9000), failed(-8900)])).lifecycle;
    assert_eq!((unknown.limit_stopped, unknown.limit_resets_at_ms), (true, 0.0));
    assert_eq!(then(&[failed(-7000), started(-6000)]), 0);
    assert_eq!(then(&[failed(-7000), started(-6000), complete(-5000)]), 0);
    for kind in [json!("cyber_policy"), json!("server_overloaded"), Value::Null] {
        assert_eq!(then(&[failed_with(-7000, json!({ "codex_error_info": kind }))]), 0);
    }
    assert_eq!(then(&[failed_with(-7000, json!("usage_limit_exceeded"))]), 0);
    assert_eq!(then(&[failed(-7000), codex(-6000, json!({ "type": "turn_aborted" }))]), 0);
}

fn read_2048(reader: &RolloutReader, path: &str) -> RolloutSignals {
    read(reader, path, 2048, 2048)
}

/// The read of a copy by a new reader: the result of a full scan.
fn full_read(path: &str) -> RolloutSignals {
    let copy = format!("{path}.copy");
    fs::copy(path, &copy).unwrap();
    read_2048(&RolloutReader::default(), &copy)
}

/// The baseline also counts the parsed lines; the bytes of an append show here that the old lines are not read again.
#[test]
fn codex_lifecycle_scan_and_its_appends_give_the_full_result() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "rollout.jsonl");
    let reader = RolloutReader::default();
    // The tail has no lifecycle event, so the reader scans the full log.
    let mut lines = vec![started(-90_000)];
    lines.extend((0..500).map(|index| token_count(-89_000 + index, full((index % 100) as f64))));
    lines.extend([token_count(-60_000, full(100.0)), premium(-59_500), complete(-59_000)]);
    lines.extend(fillers(-50_000));
    fs::write(&path, jsonl(&lines)).unwrap();
    let first = read_2048(&reader, &path).lifecycle;
    assert_eq!((first.agent_running, first.limit_resets_at_ms), (Some(false), 0.0));

    let mut lines = vec![started(-40_000), token_count(-39_500, full(95.0)), premium(-39_200), failed(-39_000)];
    lines.extend(fillers(-30_000));
    let before = reader.stats().lifecycle_bytes_read;
    append(&path, jsonl(&lines));
    let appended = read_2048(&reader, &path);
    assert_eq!(reader.stats().lifecycle_bytes_read - before, jsonl(&lines).len() as u64);
    assert_eq!(appended.lifecycle.agent_running, Some(false));
    assert_eq!(appended.lifecycle.limit_resets_at_ms, (reset_seconds() * 1000) as f64);
    assert_eq!(appended, full_read(&path));
}

#[test]
fn codex_finds_the_window_record_before_the_tail_when_the_tail_has_the_stop() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "rollout.jsonl");
    let mut lines = vec![started(-90_000), token_count(-89_000, full(96.0)), complete(-88_000)];
    lines.extend(fillers(-80_000));
    lines.extend([started(-6000), premium(-5950), failed(-5900)]);
    fs::write(&path, jsonl(&lines)).unwrap();
    let signals = read_2048(&RolloutReader::default(), &path);
    assert_eq!(signals.lifecycle.limit_resets_at_ms, (reset_seconds() * 1000) as f64);
    assert_eq!(signals, parse(&jsonl(&lines)));
}

/// The resets of a home with these logs, in seconds.
fn home_limits<const N: usize>(rollouts: [Vec<String>; N]) -> [i64; N] {
    let (folder, database) = codex_home(THREADS_SCHEMA);
    for (index, lines) in rollouts.iter().enumerate() {
        let path = at(&folder, &format!("rollout-{index}.jsonl"));
        fs::write(&path, jsonl(lines)).unwrap();
        let sql = "insert into threads (id, source, title, thread_source, archived, updated_at_ms, rollout_path)
            values (?, 'vscode', 'Synthetic', 'user', 0, ?, ?)";
        database.execute(sql, (uuid(index), now() - index as i64, path)).unwrap();
    }
    let loaded = load(&CodexReader::default(), &options(&folder), now());
    std::array::from_fn(|index| thread(&loaded, &uuid(index)).limit_resets_at_ms as i64 / 1000)
}

#[test]
fn codex_rows_use_the_profile_reset_for_a_stop_without_its_own_window_record() {
    let reset = reset_seconds();
    let limits = home_limits([
        vec![started(-9000), premium(-1100), failed(-1000)],
        vec![started(-9000), token_count(-6500, window(96.0, reset + 60)), complete(-6000)],
        vec![started(-9000), token_count(-8000, window(98.0, reset - 60)), premium(-7100), failed(-7000)],
        vec![started(-9000), complete(-8900)],
    ]);
    assert_eq!(limits, [reset + 60, 0, reset - 60, 0]);
    // A stop with no known reset in the whole home gives no limit.
    assert_eq!(home_limits([vec![started(-9000), failed(-8900)], vec![started(-9000), complete(-8900)]]), [0, 0]);
}

/// A full window seen a day ago, with a reset after that stop but before now.
fn old_stop() -> Vec<String> {
    let reset = (now() - DAY_MS) / 1000 + 5 * 3600;
    vec![started(-DAY_MS), token_count(-DAY_MS + 1000, window(100.0, reset)), failed(-DAY_MS + 2000)]
}

#[test]
fn codex_counts_its_own_reset_only_when_it_is_after_the_stop() {
    // A retry fails at once and writes no new window record, so the old reset is stale.
    assert_eq!(limit_of(&[old_stop(), vec![started(-60_000), failed(-59_000)]].concat()), 0);
    assert_eq!(limit_of(&old_stop()), (now() - DAY_MS) / 1000 + 5 * 3600);
}

#[test]
fn codex_rows_use_the_newest_home_window_record_at_or_before_the_stop() {
    let reset = reset_seconds();
    let limits = home_limits([
        vec![started(-70_000), failed(-59_000)],
        vec![started(-90_000), token_count(-80_000, full(97.0)), complete(-79_000)],
        // A newer record after the stop of thread 0 does not count for it.
        vec![started(-9000), token_count(-8000, window(100.0, reset + 900)), failed(-7000)],
    ]);
    assert_eq!(limits, [reset, 0, reset + 900]);

    // The newest record at or before the stop has a reset at or before the stop, so a newer future reset does not count.
    let stale = home_limits([
        vec![started(-70_000), token_count(-60_000, window(98.0, (now() - 30_000) / 1000)), complete(-50_000)],
        vec![started(-40_000), failed(-30_000)],
        vec![started(-25_000), token_count(-20_000, full(100.0)), failed(-10_000)],
    ]);
    assert_eq!(stale, [0, 0, reset]);

    // A low own snapshot does not explain a stop after the other session that was near the limit works again.
    let stop = -2 * 3600 * 1000;
    let own = limits_record(stop - 7_200_000, (40.0, reset - 3600), (60.0, reset + 4 * 24 * 3600));
    let resumed = home_limits([
        vec![
            started(stop - 7_300_000),
            own,
            complete(stop - 7_100_000),
            started(stop - 1000),
            premium(stop - 500),
            failed(stop),
        ],
        vec![
            started(stop - 900_000),
            token_count(stop - 600_000, window(97.0, reset - 3600)),
            complete(stop - 500_000),
            started(-30 * 60_000),
            token_count(-29 * 60_000, window(2.0, reset + 4 * 3600)),
            complete(-28 * 60_000),
        ],
    ]);
    assert_eq!(resumed[0], 0);
}

fn limits_record(offset: i64, primary: (f64, i64), secondary: (f64, i64)) -> String {
    limits(offset, window(primary.0, primary.1), window(secondary.0, secondary.1))
}

#[test]
fn codex_applies_the_stop_time_rule_in_the_full_scan_before_the_tail_and_its_appends_give_the_full_result() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "rollout.jsonl");
    let reader = RolloutReader::default();
    let mut lines = old_stop();
    lines.extend(fillers(-80_000));
    lines.extend([started(-6000), failed(-5900)]);
    fs::write(&path, jsonl(&lines)).unwrap();
    let first = read_2048(&reader, &path);
    assert_eq!(first.lifecycle.agent_running, Some(false));
    assert_eq!((first.lifecycle.limit_stopped, first.lifecycle.limit_resets_at_ms), (true, 0.0));
    assert_eq!(first, parse(&jsonl(&lines)));

    let mut lines: Vec<String> = fillers(-5000).collect();
    lines.extend([started(-4000), failed(-3900)]);
    append(&path, jsonl(&lines));
    let appended = read_2048(&reader, &path);
    assert_eq!(appended.lifecycle.limit_stopped_at_ms, (now() - 3900) as f64);
    assert_eq!(appended.lifecycle.limit_resets_at_ms, 0.0);
    assert_eq!(appended, full_read(&path));
}
