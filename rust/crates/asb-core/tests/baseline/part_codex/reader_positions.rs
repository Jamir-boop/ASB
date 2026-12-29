//! `test/reader-positions.test.mjs`: the Codex tests, with the records in memory (`support::MemoryPositions`) in place of the file of part 1B.
//! A new `RolloutReader` is a new engine.

use std::collections::HashMap;
use std::fs;
use std::sync::Arc;

use asb_core::codex::rollout::RolloutReader;
use asb_core::codex::signals::RolloutSignals;
use asb_core::js;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::codex_rollout_scan::compress;
use super::rollout_writer::RolloutWriter;
use super::support::{
    append, event, file_size, jsonl, ms, read, restart, save, sections, set_file_time, signals_value,
};
use crate::support::at;

type Saved = [HashMap<String, Value>; 2];

fn now() -> i64 {
    ms("2026-10-08T12:00:00Z")
}

struct Log {
    path: String,
    tail: u64,
}

/// The signals and the read bytes of each log.
fn read_logs(reader: &RolloutReader, logs: &[Log]) -> Vec<(RolloutSignals, u64)> {
    let bytes = || reader.stats().bytes_read + reader.stats().lifecycle_bytes_read;
    logs.iter()
        .map(|log| {
            let before = bytes();
            (read(reader, &log.path, log.tail, log.tail), bytes() - before)
        })
        .collect()
}

/// One engine run with these saved records: its reads, and what it saves.
fn engine(saved: Saved, logs: &[Log]) -> (Vec<(RolloutSignals, u64)>, Saved) {
    let reader = restart(saved);
    (read_logs(&reader, logs), save(&reader))
}

fn full(logs: &[Log]) -> Vec<(RolloutSignals, u64)> {
    read_logs(&RolloutReader::default(), logs)
}

fn signals(reads: &[(RolloutSignals, u64)]) -> Vec<&RolloutSignals> {
    reads.iter().map(|(signals, _)| signals).collect()
}

fn total(reads: &[(RolloutSignals, u64)]) -> u64 {
    reads.iter().map(|(_, bytes)| bytes).sum()
}

/// Random rollouts of the scan tests, with a prefix that is larger than the tail.
fn random_rollouts(folder: &TempDir, count: u32, seed_base: u32) -> Vec<(Log, RolloutWriter)> {
    (1..=count)
        .map(|seed| {
            let mut writer = RolloutWriter::new(seed_base + seed);
            let tail = writer.random.pick(&[512, 1024, 4096]);
            let log = Log { path: at(folder, &format!("{seed}.jsonl")), tail };
            let mut lines = writer.quiet(tail as usize * 40);
            lines.extend(random_part(&mut writer, tail));
            let bytes = writer.join(&lines);
            fs::write(&log.path, writer.finish(&bytes)).unwrap();
            (log, writer)
        })
        .collect()
}

fn random_part(writer: &mut RolloutWriter, tail: u64) -> Vec<String> {
    let count = 5 + writer.random.below(60);
    let mut lines = writer.events(count);
    match writer.random.below(3) {
        0 => lines.push(writer.lifecycle()),
        1 => lines.extend(writer.quiet(tail as usize)),
        _ => {}
    }
    lines
}

fn grow((log, writer): &mut (Log, RolloutWriter)) {
    let lines = random_part(writer, log.tail);
    let bytes = writer.join(&lines);
    append(&log.path, writer.finish(&bytes));
}

fn logs_of(rollouts: &[(Log, RolloutWriter)]) -> Vec<Log> {
    rollouts.iter().map(|(log, _)| Log { path: log.path.clone(), tail: log.tail }).collect()
}

#[test]
fn codex_lifecycle_positions_give_the_result_of_a_full_pass_after_appends() {
    let folder = TempDir::new().unwrap();
    let mut rollouts = random_rollouts(&folder, 120, 0);
    let logs = logs_of(&rollouts);
    let (_, saved) = engine(Saved::default(), &logs);
    rollouts.iter_mut().for_each(grow);
    let (resumed, _) = engine(saved, &logs);
    let full = full(&logs);
    assert_eq!(signals(&resumed), signals(&full));
    assert!(total(&resumed) < total(&full), "{} {}", total(&resumed), total(&full));
}

/// The digest and the byte counts of the baseline (`HEAD_OFF`): the logs, the signals with their key order, and the reads are the same.
#[test]
fn with_no_positions_the_codex_reader_reads_the_same_bytes_and_gives_the_same_signals_as_the_baseline() {
    let folder = TempDir::new().unwrap();
    let reader = RolloutReader::default();
    let mut results = Vec::new();
    for seed in 1..=60 {
        let mut writer = RolloutWriter::new(5000 + seed);
        let tail = writer.random.pick(&[512, 1024, 4096]);
        let path = at(&folder, &format!("{seed}.jsonl"));
        let mut lines = writer.quiet(tail * 20);
        lines.extend(writer.events(40));
        let bytes = writer.join(&lines);
        fs::write(&path, writer.finish(&bytes)).unwrap();
        results.push(signals_value(&read(&reader, &path, tail as u64, tail as u64)));
        let lines = writer.events(20);
        let bytes = writer.join(&lines);
        append(&path, writer.finish(&bytes));
        results.push(signals_value(&read(&reader, &path, tail as u64, tail as u64)));
    }
    let digest = Sha256::digest(js::stringify(&Value::from(results)));
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!((reader.stats().lifecycle_bytes_read, reader.stats().bytes_read), (3_371_140, 240_640));
    assert_eq!(digest, "d8dbee861b019cf42dc85898ee8cf04c0ffe75f632880e4fec21a2cbe5ff6e56");
}

/// Lines with no lifecycle event, no question, and no turn boundary, so the tail never gives the lifecycle.
fn filler(at_ms: i64, bytes: usize) -> String {
    let line = event(at_ms, json!({ "type": "tool_output", "text": format!("MARKEROUTPUT {}", "x".repeat(1024)) }));
    jsonl(&vec![line; bytes.div_ceil(1100)])
}

/// Rollouts whose tail has no lifecycle event, so each read scans the full log and each log gets a record.
fn plain_rollouts<const N: usize>(folder: &TempDir) -> [Log; N] {
    std::array::from_fn(|index| {
        let path = at(folder, &format!("plain-{index}.jsonl"));
        let head = jsonl(&[
            event(now() - 600_000, json!({ "type": "task_started" })),
            event(now() - 590_000, json!({ "type": "user_message", "message": "MARKERPROMPT" })),
        ]);
        fs::write(&path, head + &filler(now() - 500_000, 100 * 1024)).unwrap();
        Log { path, tail: 4096 }
    })
}

fn grow_plain(log: &Log) {
    append(&log.path, jsonl(&[event(now() - 1000, json!({ "type": "task_complete" }))]) + &filler(now(), 2048));
}

/// A new file with the old name and the same bytes.
fn replace(log: &Log) {
    let copy = format!("{}.new", log.path);
    fs::copy(&log.path, &copy).unwrap();
    fs::rename(copy, &log.path).unwrap();
}

fn swap(records: &mut HashMap<String, Value>, a: &Log, b: &Log) {
    let [of_a, of_b] = [a, b].map(|log| records.remove(&log.path).unwrap());
    records.insert(a.path.clone(), of_b);
    records.insert(b.path.clone(), of_a);
}

fn add_one(value: &mut Value) {
    *value = js::number(value.as_f64().unwrap() + 1.0);
}

#[test]
fn a_saved_record_that_does_not_agree_with_its_log_gives_a_full_read_and_the_same_result() {
    let folder = TempDir::new().unwrap();
    let logs: [Log; 7] = plain_rollouts(&folder);
    let (_, saved) = engine(Saved::default(), &logs);
    assert_eq!(saved[0].len(), 7);
    let mut damaged = saved.clone();
    let [truncated, replaced, touched, guarded, other_device, swapped, control] = &logs;
    for log in [truncated, replaced, guarded, other_device, swapped, control] {
        grow_plain(log);
    }
    // Truncation and growth with the same inode.
    let bytes = fs::read(&truncated.path).unwrap();
    fs::write(&truncated.path, [&bytes[..1000], &bytes[990..]].concat()).unwrap();
    replace(replaced);
    // The same size with a new modification time.
    set_file_time(&touched.path, js::now_ms() + 5000);
    // One changed byte in the guard bytes of a log that also grew.
    let mut bytes = fs::read(&guarded.path).unwrap();
    bytes[saved[0][&guarded.path]["size"].as_u64().unwrap() as usize - 10] = b'y';
    fs::write(&guarded.path, bytes).unwrap();
    add_one(&mut damaged[0].get_mut(&other_device.path).unwrap()["dev"]);
    swap(&mut damaged[0], swapped, control);
    let (reads, _) = engine(damaged, &logs);
    assert_eq!(signals(&reads), signals(&full(&logs)));
    for (log, (_, bytes)) in logs.iter().zip(&reads) {
        assert!(*bytes >= file_size(&log.path), "full read of {}", log.path);
    }
    // The control log with its own record resumes and reads only its tail and new bytes.
    grow_plain(control);
    let control = std::slice::from_ref(control);
    let (resumed, _) = engine(saved, control);
    assert_eq!(signals(&resumed), signals(&full(control)));
    assert!(resumed[0].1 < 32 * 1024, "{}", resumed[0].1);
}

#[test]
fn codex_tail_results_give_the_signals_of_a_full_read_for_random_logs_with_and_without_appends() {
    let folder = TempDir::new().unwrap();
    let mut rollouts = random_rollouts(&folder, 100, 300);
    let logs = logs_of(&rollouts);
    let (first, saved) = engine(Saved::default(), &logs);
    // The same logs: every signal comes from the saved result, and the reader reads only the guard bytes.
    let (same, saved) = engine(saved, &logs);
    assert_eq!(signals(&same), signals(&first));
    assert!(same.iter().all(|(_, bytes)| *bytes <= 64));
    // One log in three grows.
    rollouts.iter_mut().step_by(3).for_each(grow);
    let (resumed, saved) = engine(saved, &logs);
    let full = full(&logs);
    assert_eq!(signals(&resumed), signals(&full));
    assert!(total(&resumed) < total(&full), "{} {}", total(&resumed), total(&full));
    // The fields of a saved result are the fields of the signals.
    let record = saved[1].values().next().unwrap();
    let keys = |value: &Value| value.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let mut fields = [keys(&record["lifecycle"]), keys(&record["tail"])].concat();
    let mut wanted = keys(&signals_value(&RolloutSignals::default()));
    fields.sort();
    wanted.sort();
    assert_eq!(fields, wanted);
}

#[test]
fn a_saved_codex_tail_result_that_does_not_agree_with_its_log_gives_a_full_read_and_the_same_signals() {
    let folder = TempDir::new().unwrap();
    let mut logs: [Log; 12] = plain_rollouts(&folder);
    let (_, mut saved) = engine(Saved::default(), &logs);
    assert_eq!(saved[1].len(), 12);
    // One log is read with another tail limit than its record has.
    logs[7].tail = 8192;
    let [_, _, touched, grown, truncated, replaced, removed, _, guarded, other_device, swap_a, swap_b] = &logs;
    set_file_time(&touched.path, js::now_ms() + 5000);
    grow_plain(grown);
    let bytes = fs::read(&truncated.path).unwrap();
    fs::write(&truncated.path, &bytes[..5000]).unwrap();
    replace(replaced);
    fs::remove_file(&removed.path).unwrap();
    // Records that do not agree with an unchanged log: the guard digest, the device, and the keys of two logs.
    saved[1].get_mut(&guarded.path).unwrap()["guard"] = "0".repeat(32).into();
    add_one(&mut saved[1].get_mut(&other_device.path).unwrap()["dev"]);
    swap(&mut saved[1], swap_a, swap_b);
    let (reads, _) = engine(saved, &logs);
    let full = full(&logs);
    // The result of the removed log is the result of a full read: unreadable.
    assert_eq!(signals(&reads), signals(&full));
    assert!(reads[6].0.unreadable);
    for (index, ((_, bytes), (_, full_bytes))) in reads.iter().zip(&full).enumerate() {
        match index {
            0 | 1 => assert!(*bytes <= 64, "an unchanged log reads only its guard bytes"),
            6 => {}
            _ => assert!(*bytes >= (*full_bytes).min(4096), "log {index} is read"),
        }
    }
}

/// Made-up compressed logs with text that must not reach the positions file, and their lines.
fn compressed_rollouts<const N: usize>(folder: &TempDir) -> ([Log; N], Vec<String>) {
    let texts: Vec<String> = (0..N as i64)
        .map(|index| {
            let start = now() - index * 60_000 - 1000;
            let mut lines = vec![
                event(start, json!({ "type": "user_message", "message": "MARKERPROMPT" })),
                event(start + 100, json!({ "type": "task_started" })),
            ];
            match index % 3 {
                0 => lines.push(event(start + 200, json!({ "type": "task_complete" }))),
                1 => {
                    let window = json!({ "used_percent": 98, "resets_at": now() / 1000 + 3600 });
                    let limits = json!({ "type": "token_count", "rate_limits": { "primary": window } });
                    lines.extend([event(start + 200, limits), event(start + 300, json!({ "type": "task_complete" }))]);
                }
                _ => {}
            }
            jsonl(&lines) + &filler(start + 400, 80 * 1100)
        })
        .collect();
    let logs = std::array::from_fn(|index| Log { path: at(folder, &format!("rollout-{index}.jsonl")), tail: 4096 });
    for (log, text) in logs.iter().zip(&texts) {
        fs::write(compressed_path(log), compress(text)).unwrap();
    }
    (logs, texts)
}

fn compressed_path(log: &Log) -> String {
    format!("{}.zst", log.path)
}

#[test]
fn compressed_codex_logs_save_their_signals_and_read_only_the_guard_after_an_engine_restart() {
    let folder = TempDir::new().unwrap();
    let (logs, _) = compressed_rollouts::<6>(&folder);
    let (first, saved) = engine(Saved::default(), &logs);
    assert_eq!(saved[1].len(), 6);
    for log in &logs {
        let record = &saved[1][&log.path];
        let size = file_size(&compressed_path(log));
        assert_eq!(record["compressed"], true);
        assert_eq!((record["size"].as_u64(), record["guardBytes"].as_u64()), (Some(size), Some(size.min(64))));
    }
    assert!(!format!("{saved:?}").contains("MARKER"));
    let reader = restart(saved);
    let reads = read_logs(&reader, &logs);
    assert_eq!(reader.stats().decompressions, 0);
    assert!(reads.iter().all(|(_, bytes)| *bytes <= 64));
    assert_eq!(signals(&reads), signals(&first));
    assert_eq!(signals(&reads), signals(&full(&logs)));
}

#[test]
fn a_changed_compressed_codex_log_is_decompressed_again_and_has_the_same_signals_as_a_full_read() {
    let folder = TempDir::new().unwrap();
    let (logs, texts) = compressed_rollouts::<3>(&folder);
    let (_, saved) = engine(Saved::default(), &logs);
    set_file_time(compressed_path(&logs[1]), js::now_ms() + 5000);
    let extra = jsonl(&[event(now(), json!({ "type": "task_complete" }))]);
    fs::write(compressed_path(&logs[2]), compress(texts[2].clone() + &extra)).unwrap();
    let reader = restart(saved);
    let reads = read_logs(&reader, &logs);
    assert_eq!(reader.stats().decompressions, 2);
    assert_eq!(signals(&reads), signals(&full(&logs)));
    assert!(reads[0].1 <= 64);
}

#[test]
fn bad_compressed_codex_records_and_a_plain_log_with_the_same_path_do_not_share_saved_results() {
    let folder = TempDir::new().unwrap();
    let (logs, texts) = compressed_rollouts::<4>(&folder);
    let (_, saved) = engine(Saved::default(), &logs);
    let mut bad = saved.clone();
    let [damaged, wrong_guard, foreign, control] = &logs;
    bad[1].get_mut(&damaged.path).unwrap()["tail"]["awaitingUserInput"] = "yes".into();
    bad[1].get_mut(&wrong_guard.path).unwrap()["guard"] = "0".repeat(32).into();
    let other = bad[1][&control.path].clone();
    bad[1].insert(foreign.path.clone(), other);
    let reader = restart(bad);
    assert_eq!(signals(&read_logs(&reader, &logs)), signals(&full(&logs)));
    assert_eq!(reader.stats().decompressions, 3);

    // The same plain path has a plain file now. Its signature cannot use the compressed record.
    let control = std::slice::from_ref(control);
    fs::write(&control[0].path, &texts[3]).unwrap();
    let reader = restart(saved);
    let cross = read_logs(&reader, control);
    assert_eq!(reader.stats().decompressions, 0, "the plain log is not decompressed");
    assert!(cross[0].1 > 64, "the full plain tail is read");
    assert_eq!(signals(&cross), signals(&full(control)));

    // The cross read saved its plain result under the same key, so the compressed log is read again, not used.
    let saved = save(&reader);
    fs::remove_file(&control[0].path).unwrap();
    let reader = restart(saved);
    assert_eq!(signals(&read_logs(&reader, control)), signals(&full(control)));
    assert_eq!(reader.stats().decompressions, 1);
}

#[test]
fn an_unreadable_compressed_codex_log_is_not_saved_and_is_decompressed_again() {
    let folder = TempDir::new().unwrap();
    let log = Log { path: at(&folder, "rollout-bad.jsonl"), tail: 4096 };
    fs::write(compressed_path(&log), "not a zstd stream").unwrap();
    let mut saved = Saved::default();
    for _ in 0..2 {
        let reader = restart(saved);
        assert!(read_logs(&reader, std::slice::from_ref(&log))[0].0.unreadable);
        assert_eq!(reader.stats().decompressions, 1);
        saved = save(&reader);
        assert!(saved[1].is_empty());
    }
}

/// The record half of `a missing, damaged, old, or foreign positions file gives full reads, and a bad record is dropped alone`.
#[test]
fn a_bad_record_is_dropped_alone() {
    let folder = TempDir::new().unwrap();
    let logs: [Log; 3] = plain_rollouts(&folder);
    let (_, saved) = engine(Saved::default(), &logs);
    logs.iter().for_each(grow_plain);
    let full = full(&logs);
    let size = saved[0][&logs[1].path]["size"].as_u64().unwrap();
    let changes: [(&str, &str, Value); 4] = [
        ("negative offset", "offset", json!(-1)),
        ("offset after size", "offset", json!(size + 1)),
        ("ID with a space", "questions", json!([["call one", 0, 1, [0]]])),
        ("text field", "note", json!("MARKERPROMPT")),
    ];
    for (name, key, value) in changes {
        let mut bad = saved.clone();
        bad[0].get_mut(&logs[1].path).unwrap()[key] = value;
        let (reads, _) = engine(bad, &logs);
        assert_eq!(signals(&reads), signals(&full), "{name}");
        assert!(reads[1].1 > reads[0].1 * 4, "{name}");
    }
}

/// The reader half of `a saved record that fails its full check gives a full read and is not carried to the next file`: the store drops a record
/// that a reader took, and the next save has only the new one.
#[test]
fn a_saved_record_that_fails_its_full_check_gives_a_full_read() {
    let folder = TempDir::new().unwrap();
    let logs: [Log; 1] = plain_rollouts(&folder);
    let (first, mut saved) = engine(Saved::default(), &logs);
    for record in saved.iter_mut().flat_map(HashMap::values_mut) {
        record["note"] = "MARKERPROMPT".into();
    }
    let (reads, next) = engine(saved, &logs);
    assert_eq!(reads, first);
    assert!(!format!("{next:?}").contains("MARKERPROMPT"));
    assert_eq!(
        next.map(|records| records.into_keys().collect::<Vec<_>>()),
        [[logs[0].path.clone()], [logs[0].path.clone()]]
    );
}

/// The reader half of `the positions file has no message text, path, folder name, or raw guard bytes`: the key order, and a question ID that is
/// not a plain ID.
#[test]
fn the_records_have_the_keys_in_the_order_of_the_file_and_only_plain_question_ids() {
    let folder = TempDir::new().unwrap();
    let logs: [Log; 2] = plain_rollouts(&folder);
    for (log, id) in logs.iter().zip(["call_ok", "call /MARKERFOLDER"]) {
        let questions = json!({ "questions": [{ "id": "one", "question": "MARKERQUESTION" }] }).to_string();
        let ask = json!({ "type": "function_call", "name": "request_user_input_async", "call_id": id, "arguments": questions });
        append(&log.path, jsonl(&[event(now(), ask)]) + &filler(now(), 8192));
    }
    let reader = restart(Saved::default());
    let reads = read_logs(&reader, &logs);
    assert!(reads.iter().all(|(signals, _)| signals.questions.awaiting_user_input));
    let saved = save(&reader);
    // The tail result has no ID, so both logs get one.
    assert_eq!((saved[0].keys().collect::<Vec<_>>(), saved[1].len()), (vec![&logs[0].path], 2));
    let text = format!("{:?}", saved.each_ref().map(|records| records.values().collect::<Vec<_>>()));
    assert!(!text.contains("MARKER") && !text.contains(&*logs[0].path));
    let record = &saved[0][&logs[0].path];
    assert_eq!(record["questions"], json!([["call_ok", 1, now(), [0]]]));
    let keys = |value: &Value| value.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(" ");
    assert_eq!(keys(record), "k atMs dev ino size mtimeMs ctimeMs offset guard guardBytes full lifecycle questions");
    let tail = &saved[1][&logs[0].path];
    assert_eq!(
        keys(tail),
        "k atMs compressed dev ino size mtimeMs ctimeMs guard guardBytes initialBytes maxBytes lifecycle tail"
    );
    assert_eq!(
        keys(&tail["tail"]),
        "awaitingUserInput latestAgentFinalAtMs latestBlockingQuestionAtMs latestEventAtMs latestUserMessageAtMs latestUserQuestionAtMs userQuestionBlocking"
    );
    // One tail record for each log: the newest one of two limits.
    std::thread::sleep(std::time::Duration::from_millis(5));
    read(&reader, &logs[0].path, 128, 256);
    let [_, tails] = sections(&reader);
    let records = tails.records();
    let limits: Vec<Option<u64>> = records.iter().map(|record| record.entry["maxBytes"].as_u64()).collect();
    assert_eq!(limits, [Some(256), Some(4096)]);
    // Without positions, the reader keeps no guard.
    let reader = Arc::new(RolloutReader::default());
    read_logs(&reader, &logs);
    assert!(sections(&reader).iter().all(|section| section.records().is_empty()));
}
