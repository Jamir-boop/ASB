//! `test/codex-rollout-scan.test.mjs`. There is no case without zstd (decision D-09).

use asb_core::codex::rollout::{DEFAULT_INITIAL_BYTES, DEFAULT_MAX_BYTES};
use std::fs;
use std::io::Write;
use std::sync::Arc;

use asb_core::codex::rollout::{RolloutOptions, RolloutReader, read_tail};
use asb_core::codex::signals::RolloutSignals;
use asb_core::reader::FileScan;
use serde_json::json;
use tempfile::TempDir;

use super::rollout_writer::{RolloutWriter, expected_signals};
use super::support::{append, event, file_size, ms, parse, read, trusted};
use crate::support::at;

/// The scan reads 1 MiB first, then keeps 256 bytes of overlap in each later read.
const CHUNK_BORDERS: [usize; 2] = [1024 * 1024, 2 * 1024 * 1024 - 256];
const MIB: usize = 1024 * 1024;

pub fn compress(bytes: impl AsRef<[u8]>) -> Vec<u8> {
    zstd::stream::encode_all(bytes.as_ref(), 3).unwrap()
}

fn assert_scan(reader: &RolloutReader, file_path: &str, tail_bytes: u64, label: &str) -> RolloutSignals {
    let actual = read(reader, file_path, tail_bytes, tail_bytes);
    assert_eq!(actual, expected_signals(file_path, tail_bytes), "{label}");
    actual
}

#[test]
fn codex_rollout_scan_gives_the_result_of_a_full_pass_for_random_rollouts_and_appends() {
    let folder = TempDir::new().unwrap();
    let reader = RolloutReader::default();
    let (mut lifecycle_from_scan, mut awaiting, mut appends) = (0, 0, 0);
    for seed in [1, 2, 3, 4, 5, 6, 7, 8, 9, 17] {
        let mut writer = RolloutWriter::new(seed);
        let tail_bytes = writer.random.pick(&[512, 1024, 4096]);
        let file_path = at(&folder, &format!("{seed}.jsonl"));
        let part = |writer: &mut RolloutWriter| {
            let count = 5 + writer.random.below(60);
            let mut lines = writer.events(count);
            // The tail has a lifecycle event, has no lifecycle event, or is random.
            match writer.random.below(4) {
                0 => {
                    lines.push(writer.lifecycle());
                    lines.extend((0..writer.random.below(3)).map(|_| writer.filler()));
                }
                1 => lines.push(writer.lifecycle()),
                2 => lines.extend(writer.quiet(tail_bytes)),
                _ => {}
            }
            lines
        };
        let mut lines = writer.quiet(tail_bytes * 2);
        lines.extend(part(&mut writer));
        let bytes = writer.join(&lines);
        fs::write(&file_path, writer.finish(&bytes)).unwrap();
        for step in 0..=seed % 4 {
            if step > 0 {
                let lines = part(&mut writer);
                let bytes = writer.join(&lines);
                append(&file_path, writer.finish(&bytes));
                appends += 1;
            }
            let tail_bytes = tail_bytes as u64;
            let tail = parse(&read_tail(&file_path, tail_bytes, file_size(&file_path)).unwrap().text);
            let actual = assert_scan(&reader, &file_path, tail_bytes, &format!("seed {seed} step {step}"));
            awaiting += u32::from(actual.questions.awaiting_user_input);
            lifecycle_from_scan += u32::from(tail.lifecycle.agent_running.is_none());
        }
    }
    assert!(lifecycle_from_scan > 0 && awaiting > 0 && appends > 0, "{lifecycle_from_scan} {awaiting} {appends}");
}

/// `assertScan` for a question-only checkpoint, an append to it, and a lifecycle scan after it.
#[test]
fn a_question_only_checkpoint_is_not_a_lifecycle_checkpoint() {
    let folder = TempDir::new().unwrap();
    let file_path = at(&folder, "rollout.jsonl");
    let reader = RolloutReader::default();
    let now = ms("2026-10-07T12:00:00Z");
    let filler = format!("{}\n", json!({ "payload": { "type": "tool_output", "text": "x".repeat(600) } }));
    let call = json!({ "type": "function_call", "name": "request_user_input", "call_id": "a", "arguments": "{\"questions\":[{}]}" });
    fs::write(
        &file_path,
        format!(
            "{}\n{}\n{filler}{}\n",
            event(now, json!({ "type": "task_started" })),
            event(now, call),
            event(now + 1, json!({ "type": "task_complete" }))
        ),
    )
    .unwrap();
    assert!(assert_scan(&reader, &file_path, 256, "question only").questions.awaiting_user_input);
    append(&file_path, format!("{filler}{}\n", event(now + 2, json!({ "type": "task_complete" }))));
    assert_scan(&reader, &file_path, 256, "question-only append");
    append(&file_path, &filler);
    let signals = assert_scan(&reader, &file_path, 256, "lifecycle after question only");
    assert_eq!(signals.lifecycle.latest_task_started_at_ms, now as f64);
}

#[test]
fn codex_rollout_scan_finds_question_calls_that_cross_a_read_border() {
    let folder = TempDir::new().unwrap();
    let mut awaiting = 0;
    for seed in 1..=10_u32 {
        let mut writer = RolloutWriter::new(1000 + seed);
        let file_path = at(&folder, &format!("{seed}.jsonl"));
        let mut lines = writer.events(if seed % 3 == 0 { 20 } else { 0 });
        lines.push(json!({ "type": "event_msg", "payload": { "type": "task_complete", "error": "stop" } }).to_string());
        let head = writer.join(&lines);
        let call = writer.call();
        let needle_at = call.find("request_user_input").unwrap();
        // The border is in the needle, in the bytes before it, or immediately after it.
        let border = CHUNK_BORDERS[seed as usize % 2] - writer.random.below(60) + 30;
        let pad_line =
            |text: &str| json!({ "type": "event_msg", "payload": { "type": "tool_output", "text": text } }).to_string();
        let pad = "x".repeat(border - head.len() - pad_line("").len() - 1 - needle_at);
        let mut body = head.clone();
        body.extend_from_slice(format!("{}\n", pad_line(&pad)).as_bytes());
        body.extend(writer.join(&[call]));
        let started = event(ms("2026-10-08T12:00:00Z"), json!({ "type": "task_started" }));
        let mut lines = vec![started];
        lines.extend(if seed % 4 == 0 { writer.events(10) } else { Vec::new() });
        lines.extend(if seed % 5 == 0 { writer.quiet(4096) } else { Vec::new() });
        body.extend(writer.join(&lines));
        assert_eq!(&body[border..border + 18], b"request_user_input");
        fs::write(&file_path, body).unwrap();
        let signals = assert_scan(&RolloutReader::default(), &file_path, 2048, &format!("border seed {seed}"));
        awaiting += u32::from(signals.questions.awaiting_user_input);
    }
    assert!(awaiting > 0);
}

/// The baseline counts the calls of `JSON.parse`. Here, each byte is read one time, so the search went to the tail without a stop.
#[test]
fn codex_rollout_scan_does_not_parse_lines_before_the_tail_when_no_question_call_exists() {
    let folder = TempDir::new().unwrap();
    let file_path = at(&folder, "large.jsonl");
    let mut writer = RolloutWriter::new(7);
    let record = |payload| event(ms("2026-10-07T12:00:00Z"), payload);
    let mut lines = Vec::new();
    for index in 0..6000 {
        let quoted = json!({ "name": "request_user_input", "call_id": "call_a" }).to_string();
        lines.extend([
            record(json!({ "type": "function_call_output", "call_id": format!("call_{index}"), "output": "x".repeat(400) })),
            record(json!({ "type": "agent_message", "message": "Call request_user_input when the name is \"request_user_input\"." })),
            record(json!({ "type": "tool_output", "text": quoted })),
            record(json!({ "type": "user_message", "message": "Please continue." })),
            record(json!({ "type": "task_complete" })),
        ]);
    }
    lines.extend(writer.quiet(2048));
    lines.extend([record(json!({ "type": "task_started" })), writer.filler()]);
    let bytes = writer.join(&lines);
    assert!(bytes.len() > 3 * MIB);
    fs::write(&file_path, &bytes).unwrap();
    let reader = RolloutReader::default();
    let actual = assert_scan(&reader, &file_path, 2048, "large");
    assert_eq!(actual.lifecycle.agent_running, Some(true));
    assert_eq!(reader.stats().lifecycle_bytes_read, bytes.len() as u64);
}

fn line(kind: &str) -> String {
    format!("{}\n", event(ms("2026-10-07T12:00:00Z"), json!({ "type": kind })))
}

#[test]
fn a_compressed_codex_log_gives_the_signals_of_its_plain_twin_and_the_plain_log_wins() {
    let folder = TempDir::new().unwrap();
    let reader = RolloutReader::default();
    let options = RolloutOptions::default();
    let mut running = 0;
    for seed in 1..=10 {
        let mut writer = RolloutWriter::new(5000 + seed);
        let mut lines = writer.events(10 + seed as usize);
        lines.push(writer.lifecycle());
        lines.extend(writer.quiet(1024));
        let bytes = writer.join(&lines);
        let body = writer.finish(&bytes);
        let (plain, packed) =
            (at(&folder, &format!("plain-{seed}.jsonl")), at(&folder, &format!("packed-{seed}.jsonl")));
        fs::write(&plain, &body).unwrap();
        fs::write(format!("{packed}.zst"), compress(&body)).unwrap();
        let expected = reader.read(&plain, &options, &FileScan::untrusted());
        running += u32::from(expected.lifecycle.agent_running == Some(true));
        assert_eq!(reader.read(&packed, &options, &FileScan::untrusted()), expected, "seed {seed}");
    }
    assert!(running > 0);

    // Both files: the plain log is read, never the compressed one.
    let both = at(&folder, "both.jsonl");
    fs::write(&both, line("task_started")).unwrap();
    fs::write(format!("{both}.zst"), compress(line("task_complete"))).unwrap();
    let before = reader.stats().decompressions;
    let signals = reader.read(&both, &options, &FileScan::untrusted());
    assert_eq!(signals.lifecycle.agent_running, Some(true));
    assert_eq!(reader.stats().decompressions, before);
}

#[test]
fn a_warm_scan_of_a_compressed_codex_log_uses_the_cache_and_a_change_decompresses_again() {
    let folder = TempDir::new().unwrap();
    let rollout_path = at(&folder, "warm.jsonl");
    let compressed_path = format!("{rollout_path}.zst");
    fs::write(&compressed_path, compress(line("task_started"))).unwrap();
    let reader = RolloutReader::default();
    let options = RolloutOptions { cache_scope: "zst-warm", ..RolloutOptions::default() };
    let running = |scan: &FileScan| {
        let signals = reader.read(&rollout_path, &options, scan);
        // The status check watches the compressed file, not the absent plain path.
        assert_eq!(scan.status_files().keys().collect::<Vec<_>>(), [&compressed_path]);
        signals.lifecycle.agent_running
    };
    assert_eq!(running(&FileScan::untrusted()), Some(true));
    assert_eq!(reader.stats().decompressions, 1);
    assert_eq!(running(&FileScan::untrusted()), Some(true));
    assert_eq!(running(&trusted(folder.path().to_str().unwrap())), Some(true));
    assert_eq!(reader.stats().decompressions, 1, "a warm scan does not decompress");
    fs::write(&compressed_path, compress(line("task_started") + &line("task_complete"))).unwrap();
    assert_eq!(running(&FileScan::untrusted()), Some(false));
    assert_eq!(reader.stats().decompressions, 2);
}

#[test]
fn a_compressed_codex_log_is_unreadable_when_broken() {
    let folder = TempDir::new().unwrap();
    let reader = RolloutReader::default();
    let broken = at(&folder, "broken.jsonl");
    fs::write(format!("{broken}.zst"), "not a zstd frame").unwrap();
    let unreadable = RolloutSignals { unreadable: true, ..RolloutSignals::default() };
    // Codex still writes it: the first frame is not complete.
    let frame = compress(line("task_started"));
    let cut = at(&folder, "cut.jsonl");
    fs::write(format!("{cut}.zst"), &frame[..frame.len() - 3]).unwrap();
    for path in [broken, cut, at(&folder, "absent.jsonl")] {
        assert_eq!(read(&reader, &path, 4096, 4096), unreadable);
    }
    assert_eq!(reader.read("", &RolloutOptions::default(), &FileScan::untrusted()), Arc::default());
    // A complete first frame gives its lines, also when the next frame is not complete.
    let two = at(&folder, "two.jsonl");
    fs::write(format!("{two}.zst"), [&frame[..], &frame[..frame.len() - 3]].concat()).unwrap();
    assert_eq!(read(&reader, &two, 4096, 4096).lifecycle.agent_running, Some(true));
}

#[test]
fn a_compressed_codex_log_larger_than_16_mib_gives_the_signals_of_its_whole_text_and_a_line_over_1_mib_is_skipped() {
    let folder = TempDir::new().unwrap();
    let line = |offset: i64, payload| event(ms("2026-10-07T12:00:00Z") + offset, payload);
    // 20 MiB of filler between a turn start and its end, a 2 MiB line with no signal, and an open question at the end.
    let filler = line(1000, json!({ "type": "tool_output", "text": "x".repeat(1000) }));
    let mut lines = vec![line(0, json!({ "type": "task_started" }))];
    lines.extend(std::iter::repeat_n(filler, 20 * 1024));
    lines.extend([
        json!({ "type": "event_msg", "payload": { "type": "tool_output", "text": "y".repeat(2 * MIB) } }).to_string(),
        line(2000, json!({ "type": "agent_message", "message": "Done.", "phase": "final_answer" })),
        line(3000, json!({ "type": "task_complete" })),
        line(4000, json!({ "type": "user_message", "message": "Please continue." })),
        line(5000, json!({ "type": "task_started" })),
    ]);
    let text = lines.join("\n");
    assert!(text.len() > 22 * MIB);
    let rollout_path = at(&folder, "large.jsonl");
    let mut file = fs::File::create(format!("{rollout_path}.zst")).unwrap();
    file.write_all(&compress(&text)).unwrap();
    let actual = read(&RolloutReader::default(), &rollout_path, DEFAULT_INITIAL_BYTES, DEFAULT_MAX_BYTES);
    assert_eq!(actual.lifecycle.agent_running, Some(true));
    assert_eq!(actual, parse(&text));
}

/// An event that comes while a log is read: the result stays, but the next trusted scan looks at the file again.
#[test]
fn a_read_that_began_before_an_invalidate_is_not_trusted_after_it() {
    let folder = TempDir::new().unwrap();
    let rollout_path = at(&folder, "rollout.jsonl");
    fs::write(&rollout_path, line("task_started")).unwrap();
    let reader = Arc::new(RolloutReader::default());

    struct InvalidateAtRead(Arc<RolloutReader>, String);
    impl asb_core::positions_api::PositionSource for InvalidateAtRead {
        fn take(&self, file_path: &str) -> Option<serde_json::Value> {
            // The stat of the read is done, and its result is not saved.
            append(&self.1, line("task_complete"));
            self.0.invalidate(Some(file_path));
            None
        }

        fn digest(&self, _: &[u8]) -> String {
            String::new()
        }
    }
    let [_, tail] = reader.position_sections();
    tail.use_positions(Some(Arc::new(InvalidateAtRead(reader.clone(), rollout_path.clone()))));
    let scan = trusted(folder.path().to_str().unwrap());
    let running = || reader.read(&rollout_path, &RolloutOptions::default(), &scan).lifecycle.agent_running;
    assert_eq!(running(), Some(true), "the size of the stat limits the read");
    assert_eq!(running(), Some(false), "the event counts");
    assert_eq!(running(), Some(false));
    assert_eq!((reader.stats().hits, reader.stats().misses), (1, 2));
}
