//! `test/usage-scan-cache.test.mjs`; the test of the private files is in `baseline/usage_scan_cache.rs`. Also the damaged files of
//! `test/usage-kept-sessions.test.mjs`.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use asb_core::js;
use asb_core::platform::Platform;
use asb_core::safe_file::write_private_file;
use asb_core::usage::Part;
use asb_core::usage::format_codex::CodexScanState;
use asb_core::usage::format_pi::PiScanState;
use asb_core::usage::scan::*;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::{counts, ms, scan, tokens};
use crate::support::at;

fn stamp(offset_ms: i64) -> String {
    js::to_iso_string(ms("2026-10-20T10:00:00Z") + offset_ms as f64).unwrap()
}

fn turn(model: &str) -> String {
    let payload = json!({ "type": "turn_context", "model": model, "cwd": "SECRETFOLDER" });
    json!({ "type": "turn_context", "timestamp": stamp(0), "payload": payload }).to_string()
}

fn usage(input: i64, output: i64) -> Value {
    json!({
        "input_tokens": input, "cached_input_tokens": 0, "cache_write_input_tokens": 0, "output_tokens": output,
        "reasoning_output_tokens": 0, "total_tokens": input + output,
    })
}

fn count(last: (i64, i64), total: (i64, i64), offset_ms: i64) -> String {
    let info = json!({ "last_token_usage": usage(last.0, last.1), "total_token_usage": usage(total.0, total.1) });
    json!({ "type": "event_msg", "timestamp": stamp(offset_ms), "payload": { "type": "token_count", "info": info } })
        .to_string()
}

fn meta(id: &str) -> String {
    json!({ "type": "session_meta", "timestamp": stamp(5), "payload": { "id": id } }).to_string()
}

fn text() -> String {
    let payload = json!({ "type": "message", "content": "SECRETTEXT ".repeat(50) });
    json!({ "type": "response_item", "timestamp": stamp(0), "payload": payload }).to_string()
}

fn lines(lines: &[String]) -> String {
    format!("{}\n", lines.join("\n"))
}

fn append(file: &str, text: &str) {
    fs::File::options().append(true).open(file).unwrap().write_all(text.as_bytes()).unwrap();
}

/// The output tokens of an entry.
fn sum(entry: &ScanEntry) -> f64 {
    counts(entry).iter().map(|tokens| tokens.output).sum()
}

fn codex(file: &str, previous: Option<&Arc<ScanEntry>>) -> (Arc<ScanEntry>, usize) {
    scan(file, previous, FileApp::Codex, None)
}

fn load(file: &str) -> ScanCache {
    load_usage_cache(file, Platform::CURRENT, None).unwrap()
}

fn save(file: &str, cache: &ScanCache) {
    save_usage_cache(file, cache, Platform::CURRENT, None).unwrap();
}

fn write_private(file: &str, bytes: &[u8]) {
    write_private_file(file, Platform::CURRENT, |handle| handle.write_all(bytes)).unwrap();
}

fn gzip(text: &str) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(text.as_bytes()).unwrap();
    encoder.finish().unwrap()
}

fn gunzip(bytes: &[u8]) -> String {
    std::io::read_to_string(GzDecoder::new(bytes)).unwrap()
}

/// A cache with the entry of one small Codex file.
fn small_cache(dir: &TempDir) -> ScanCache {
    let transcript = at(dir, "a.jsonl");
    fs::write(&transcript, lines(&[turn("gpt-test-1"), count((10, 2), (10, 2), 1000)])).unwrap();
    ScanCache::from_iter([(path_key(&transcript), codex(&transcript, None).0)])
}

fn record(quarter: i64, model: &str, output: i64, key: Option<&str>) -> ScanRecord {
    ScanRecord {
        quarter: quarter as f64,
        model: model.into(),
        tokens: tokens(1, 2, 3, output),
        key: key.map(Into::into),
    }
}

fn made_up_entry(app: FileApp, state: ReaderState, record: ScanRecord) -> ScanEntry {
    ScanEntry {
        app,
        size: 10.0,
        mtime_ms: 1.0,
        offset: 10,
        guard_length: 10,
        guard_hash: "a".repeat(32),
        tail: Some(TailGuard { length: 10, hash: "b".repeat(32) }),
        state,
        records: vec![record],
    }
}

fn codex_state() -> ReaderState {
    ReaderState::Codex(CodexScanState { model: "gpt-test-1".into(), ..CodexScanState::default() })
}

#[test]
fn a_grown_file_reads_only_its_new_bytes_with_the_model_carried_over() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "rollout.jsonl");
    let head = lines(&[meta("session-1"), turn("gpt-test-1"), text(), count((100, 20), (100, 20), 1000), text()]);
    fs::write(&file, &head).unwrap();
    let (first, bytes_read) = codex(&file, None);
    assert_eq!(bytes_read, head.len() + 64);
    assert_eq!(first.offset, head.len() as u64);
    assert_eq!(sum(&first), 20.0);
    // Unchanged: no read at all.
    let (unchanged, bytes_read) = codex(&file, Some(&first));
    assert!(Arc::ptr_eq(&unchanged, &first) && bytes_read == 0);
    // Appended lines, and an unterminated line that waits for its newline.
    let tail = lines(&[count((10, 5), (110, 25), 2000), text()]);
    let partial = count((10, 7), (120, 32), 3000);
    append(&file, &format!("{tail}{partial}"));
    let (second, bytes_read) = codex(&file, Some(&first));
    // The head guard and the tail guard (64 bytes each), then the new bytes.
    assert_eq!(bytes_read, 2 * 64 + tail.len() + partial.len());
    assert_eq!(second.offset, (head.len() + tail.len()) as u64);
    assert_eq!(sum(&second), 25.0);
    assert_eq!(&*second.records[0].model, "gpt-test-1");
    assert_eq!(sum(&first), 20.0, "the old entry does not change");
    append(&file, "\n");
    assert_eq!(sum(&codex(&file, Some(&second)).0), 32.0);
}

#[test]
fn a_truncated_file_or_one_whose_first_bytes_changed_is_read_again_from_0() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "rollout.jsonl");
    let all = [turn("gpt-test-1"), count((100, 20), (100, 20), 1000), count((10, 5), (110, 25), 2000)];
    fs::write(&file, lines(&all)).unwrap();
    let (first, _) = codex(&file, None);
    assert_eq!(sum(&first), 25.0);
    let shorter = lines(&all[..2]);
    fs::write(&file, &shorter).unwrap();
    let (truncated, bytes_read) = codex(&file, Some(&first));
    assert_eq!(bytes_read, shorter.len() + 64);
    assert_eq!(sum(&truncated), 20.0);
    let filler = "x".repeat(first.size as usize);
    fs::write(&file, lines(&[meta("other"), turn("gpt-test-2"), count((100, 9), (100, 9), 1000), filler])).unwrap();
    let (changed, _) = codex(&file, Some(&first));
    assert_eq!((changed.records.len(), &*changed.records[0].model, sum(&changed)), (1, "gpt-test-2", 9.0));
}

#[test]
fn the_disk_cache_is_private_keyed_by_hashes_and_has_no_path_title_or_text() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("SECRETFOLDER")).unwrap();
    let transcript = at(&dir, "SECRETFOLDER/SECRETTITLE.jsonl");
    fs::write(&transcript, lines(&[turn("gpt-test-1"), text(), count((100, 20), (100, 20), 1000)])).unwrap();
    let claude = at(&dir, "SECRETFOLDER/claude.jsonl");
    let message = json!({
        "id": "SECRETMESSAGE", "model": "claude-test-5", "content": [{ "type": "text", "text": "SECRETTEXT" }],
        "usage": { "input_tokens": 1, "output_tokens": 2 },
    });
    let line = json!({
        "type": "assistant", "timestamp": stamp(0), "sessionId": "SECRETSESSION", "requestId": "SECRETREQUEST", "message": message,
    });
    fs::write(&claude, format!("{line}\n")).unwrap();
    let cache = ScanCache::from_iter([
        (path_key(&transcript), codex(&transcript, None).0),
        (path_key(&claude), scan(&claude, None, FileApp::Claude, None).0),
    ]);
    let file = at(&dir, "cache/usage/usage-cache.json.gz");
    save(&file, &cache);
    let folder = Path::new(&file).parent().unwrap();
    #[cfg(unix)]
    {
        use asb_core::safe_file::mode;
        assert_eq!(mode(&fs::metadata(&file).unwrap()), 0o600);
        assert_eq!(mode(&fs::metadata(folder).unwrap()), 0o700);
    }
    let bytes = fs::read(&file).unwrap();
    assert_eq!(bytes[..2], [0x1f, 0x8b]);
    let text = gunzip(&bytes);
    for secret in ["SECRET", dir.path().to_str().unwrap(), "rollout", ".jsonl", "session-1"] {
        assert!(!text.contains(secret), "{secret}");
    }
    let document: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        document["files"].as_object().unwrap().keys().collect::<Vec<_>>(),
        [&path_key(&transcript), &path_key(&claude)]
    );
    assert_eq!(load(&file), cache);
    assert_eq!(asb_core::folder::read_dir_sorted(folder).unwrap().len(), 1, "no temporary file is left");
}

#[test]
fn a_cache_larger_than_one_gzip_slice_saves_and_loads_equal() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "usage/usage-cache.json.gz");
    let entry = |index: i64| {
        let row = |row: i64| {
            record(index + row, &format!("gpt-test-{}", row % 3), index, Some(&format!("key-{index}-{row}")))
        };
        let entry = ScanEntry {
            size: index as f64,
            mtime_ms: index as f64,
            offset: index as u64,
            guard_length: 0,
            tail: None,
            records: (0..10).map(row).collect(),
            ..made_up_entry(FileApp::Codex, codex_state(), record(0, "", 0, None))
        };
        (path_key(&format!("made-up-{index}")), Arc::new(entry))
    };
    let cache: ScanCache = (0..8000).map(entry).collect();
    assert!(encode_scan_cache(&cache, None).len() > 2 * CACHE_SLICE_CHARS);
    save(&file, &cache);
    assert_eq!(load(&file), cache);
}

#[test]
fn a_broken_or_unsafe_cache_file_is_ignored_and_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "usage/usage-cache.json.gz");
    write_private(&file, b"{\"version\":1,\"models\":[");
    assert!(load(&file).is_empty());
    let entry =
        ScanEntry { tail: None, ..made_up_entry(FileApp::Codex, codex_state(), record(1, "gpt-test-1", 4, None)) };
    save(&file, &ScanCache::from_iter([(path_key("a"), Arc::new(entry.clone()))]));
    assert_eq!(load(&file).len(), 1);
    // An entry with a bad record or a bad state is dropped whole.
    let bad_record = ScanEntry { records: vec![record(-1, "gpt-test-1", 4, None)], ..entry.clone() };
    let entries = [("a", entry.clone()), ("b", entry), ("c", bad_record)];
    let encoded =
        encode_scan_cache(&entries.into_iter().map(|(key, entry)| (path_key(key), Arc::new(entry))).collect(), None);
    let mut document: Value = serde_json::from_str(&encoded).unwrap();
    document["files"][path_key("b")]["cs"] = json!({ "model": 1 });
    let decoded = decode_scan_cache(&document.to_string(), None).unwrap();
    assert_eq!(decoded.keys().collect::<Vec<_>>(), [&path_key("a")]);
    #[cfg(unix)]
    {
        asb_core::safe_file::set_mode(&file, 0o644).unwrap();
        assert!(load(&file).is_empty());
    }
}

#[test]
fn a_plain_cache_loads_only_without_gzip_and_is_removed_only_after_a_successful_compressed_save() {
    let dir = tempfile::tempdir().unwrap();
    let cache = small_cache(&dir);
    let file = at(&dir, "usage/usage-cache.json.gz");
    let old = file.strip_suffix(".gz").unwrap();
    let encoded = encode_scan_cache(&cache, None);
    write_private(old, encoded.as_bytes());
    assert_eq!(load(&file), cache);
    fs::create_dir(&file).unwrap();
    assert!(save_usage_cache(&file, &cache, Platform::CURRENT, None).is_err());
    assert_eq!(fs::read_to_string(old).unwrap(), encoded);
    fs::remove_dir(&file).unwrap();
    save(&file, &cache);
    assert!(!Path::new(old).exists());
    assert_eq!(load(&file), cache);
    // A broken gzip must not fall back to an obsolete plain cache.
    write_private(old, encoded.as_bytes());
    write_private(&file, b"not gzip");
    assert!(load(&file).is_empty());
    // A `null` entry: an empty cache from gzip, and an error from the plain file, as in ASB 1.26.
    let null_entry = r#"{"version":3,"models":[],"files":{"a":null}}"#;
    write_private(&file, &gzip(null_entry));
    assert!(load(&file).is_empty());
    fs::remove_file(&file).unwrap();
    write_private(old, null_entry.as_bytes());
    assert!(load_usage_cache(&file, Platform::CURRENT, None).is_err());
    write_private(old, b"{broken JSON");
    assert!(load(&file).is_empty());
}

/// No baseline test of its own: libuv makes the call again (D-43).
#[cfg(target_os = "linux")]
#[test]
fn a_save_goes_on_when_the_disk_interrupts_the_delete_of_the_plain_cache() {
    let name = "part_usage::usage_scan_cache::a_save_goes_on_when_the_disk_interrupts_the_delete_of_the_plain_cache";
    if crate::runtime_text::with_each_change_interrupted(name).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "usage/usage-cache.json.gz");
    write_private(file.strip_suffix(".gz").unwrap(), b"{}");
    save(&file, &small_cache(&dir));
    assert_eq!(crate::support::names(at(&dir, "usage")), ["usage-cache.json.gz"]);
}

/// The next test has the file of another user.
#[test]
fn gzip_caches_reject_links_unsafe_modes_and_broken_json() {
    let dir = tempfile::tempdir().unwrap();
    let cache = small_cache(&dir);
    let file = at(&dir, "usage/usage-cache.json.gz");
    save(&file, &cache);
    assert_eq!(load(&file), cache);
    #[cfg(unix)]
    {
        use asb_core::safe_file::set_mode;
        let target = format!("{file}.target");
        fs::rename(&file, &target).unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert!(load(&file).is_empty());
        fs::rename(&target, &file).unwrap();
        set_mode(&file, 0o644).unwrap();
        assert!(load(&file).is_empty());
        set_mode(&file, 0o600).unwrap();
        let folder = Path::new(&file).parent().unwrap();
        set_mode(folder, 0o755).unwrap();
        assert!(load(&file).is_empty());
        set_mode(folder, 0o700).unwrap();
        assert_eq!(load(&file), cache);
    }
    write_private(&file, &gzip("{broken JSON"));
    assert!(load(&file).is_empty());
    // The bytes after the last member: a next member counts, zeros are ignored, and other bytes make the file bad, as in Node.js.
    let encoded = encode_scan_cache(&cache, None);
    let (start, end) = encoded.split_at(encoded.len() / 2);
    write_private(&file, &[gzip(start), gzip(end), vec![0, 1, 2]].concat());
    assert_eq!(load(&file), cache);
    for bytes in [[gzip(&encoded), b"x".to_vec()].concat(), gzip(&encoded)[..20].to_vec(), Vec::new()] {
        write_private(&file, &bytes);
        assert!(load(&file).is_empty());
    }
}

/// The baseline test changes the owner in the result of `handle.stat()`. A test cannot make a file of another user, so here the files are of the
/// system, or this user is root for a moment. `open_private_file` has one check for the folder and the file.
#[cfg(unix)]
#[test]
fn a_file_or_folder_of_another_user_is_not_private() {
    use asb_core::safe_file::{mode, open_private_file, owned};
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "usage/usage-cache.json.gz");
    save(&file, &small_cache(&dir));
    let is_owned = |file: &str, platform| owned(&fs::metadata(file).unwrap(), platform);
    assert!(is_owned(&file, Platform::Linux) && open_private_file(&file, Platform::Linux).unwrap().is_some());
    if is_owned("/", Platform::Linux) {
        eprintln!("The user of this test is root: no file has another owner.");
        return;
    }
    assert!(!is_owned("/etc/passwd", Platform::Linux));
    assert!(is_owned("/etc/passwd", Platform::Windows));
    // Without the check of the owner, a private folder of root is an error (EACCES).
    if fs::symlink_metadata("/root").is_ok_and(|info| mode(&info) & 0o777 == 0o700) {
        assert!(open_private_file("/root/usage-cache.json.gz", Platform::Linux).unwrap().is_none());
    }
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        assert_eq!(load(&file).len(), 1);
        assert!(crate::support::with_call_result("getuid", 0, || load(&file)).is_empty());
    }
}

/// The longest text of Node.js, in UTF-16 units.
const MAX_TEXT_LENGTH: u64 = 0x1fff_ffe8;

/// Condition C-16: a damaged file has the limits of Node.js, so it does not fill the memory. The results are the ones of `loadUsageCache` and
/// `loadUsageSessions` with the same files. Windows gives a file its whole size on the disk.
#[cfg(unix)]
#[test]
fn a_very_large_cache_or_sessions_file_gives_no_entries_and_does_not_fill_the_memory() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "usage/usage-cache.json.gz");
    let old = file.strip_suffix(".gz").unwrap();
    let encoded = encode_scan_cache(&small_cache(&dir), None);
    let grow = |file: &str, size: u64| fs::File::options().write(true).open(file).unwrap().set_len(size).unwrap();
    write_private(&file, b"");
    grow(&file, 40 << 30);
    assert!(load(&file).is_empty());
    assert_eq!(load_usage_sessions(&file, Platform::CURRENT), None);
    // Zeros after the last member do not count, at each length.
    write_private(&file, &gzip(&encoded));
    grow(&file, 40 << 30);
    assert_eq!(load(&file).len(), 1);
    fs::remove_file(&file).unwrap();
    for size in [MAX_TEXT_LENGTH + 1, 0x7fff_ffff, 3 << 30] {
        write_private(old, encoded.as_bytes());
        assert_eq!(load(&file).len(), 1);
        grow(old, size);
        assert!(load(&file).is_empty());
    }
}

/// The text of the file is valid JSON with spaces before its last bracket. `TextBytes` has a test for a text at the limit.
#[test]
fn a_gzip_cache_above_the_text_limit_of_node_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "usage/usage-cache.json.gz");
    let encoded = encode_scan_cache(&small_cache(&dir), None);
    let start = gzip(&encoded[..encoded.len() - 1]);
    let spaces = |count: u64| gzip(&" ".repeat(count as usize));
    write_private(&file, &[&*start, &spaces(5), &gzip("}")].concat());
    assert_eq!(load(&file).len(), 1);
    let rest = MAX_TEXT_LENGTH + 1 - encoded.len() as u64;
    let block = spaces(1 << 20).repeat((rest >> 20) as usize);
    write_private(&file, &[start, block, spaces(rest % (1 << 20)), gzip("}")].concat());
    assert!(load(&file).is_empty());
}

/// Node.js throws for such a line, so the caller keeps its old entry, or none.
#[test]
fn a_line_with_usage_above_the_text_limit_of_node_fails_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "claude.jsonl");
    let line = json!({
        "type": "assistant", "timestamp": stamp(0), "message": { "model": "claude-test-5", "usage": { "output_tokens": 5 } },
    });
    // The zeros after the first line are a hole in the file: that line is no JSON, but Node.js makes a text of it first.
    let write = |start: &str, length: u64| {
        let mut handle = fs::File::create(&file).unwrap();
        handle.write_all(start.as_bytes()).unwrap();
        handle.seek(SeekFrom::Start(length)).unwrap();
        handle.write_all(format!("\n{line}\n").as_bytes()).unwrap();
    };
    let read = || {
        let info = asb_core::data_cache::path_signature(&file).unwrap();
        scan_file(&file, &info, None, FileApp::Claude, None, &mut 0, &mut || {})
    };
    write("\"usage\"", MAX_TEXT_LENGTH);
    assert_eq!(sum(&read().unwrap()), 5.0);
    write("\"usage\"", MAX_TEXT_LENGTH + 1);
    assert!(read().is_err());
    // Nobody makes a text of a line without a marker.
    write("", MAX_TEXT_LENGTH + 1);
    assert_eq!(sum(&read().unwrap()), 5.0);
}

#[test]
fn array_parsers_keep_every_record_in_order_and_both_new_formats_survive_the_disk_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let grok = at(&dir, "updates.jsonl");
    let models = json!({ "grok-test-a": { "inputTokens": 3 }, "grok-test-b": { "outputTokens": 4 } });
    let update = json!({ "sessionUpdate": "turn_completed", "prompt_id": "p", "usage": { "modelUsage": models } });
    let line = json!({ "timestamp": ms("2026-10-20T10:00:00Z"), "params": { "sessionId": "a", "update": update } });
    fs::write(&grok, format!("{line}\n")).unwrap();
    let pi = at(&dir, "pi.jsonl");
    let line = json!({ "type": "usage", "id": "a", "timestamp": stamp(0), "provider": "test", "model": "model-a", "usage": { "output": 5 } });
    fs::write(&pi, format!("{line}\n")).unwrap();
    let (first, _) = scan(&grok, None, FileApp::Grok, None);
    let rows: Vec<_> = first.records.iter().map(|record| (&*record.model, record.tokens)).collect();
    assert_eq!(rows, [("grok-test-a", tokens(3, 0, 0, 0)), ("grok-test-b", tokens(0, 0, 0, 4))]);
    let (second, _) = scan(&pi, None, FileApp::Pi, None);
    let cache = ScanCache::from_iter([(path_key(&grok), first), (path_key(&pi), second)]);
    let encoded = encode_scan_cache(&cache, None);
    assert!(encoded.starts_with("{\"version\":3,"));
    assert_eq!(decode_scan_cache(&encoded, None).unwrap(), cache);
    // A version 2 cache kept the first output count of a repeated key: it is read again.
    assert!(decode_scan_cache(&encoded.replacen("\"version\":3", "\"version\":2", 1), None).unwrap().is_empty());
}

/// The timer of Node.js that keeps the event loop alive has no port: the rest is a sleep of the scan thread.
#[test]
fn the_scan_yielder_rests_3_times_the_cpu_time_of_its_work_at_most_200_ms_and_without_a_rest_ratio_it_does_not_wait() {
    assert_eq!((SCAN_REST_RATIO, MAX_REST_MS), (3.0, 200.0));
    let (clock, cpu, waits) = (Cell::new(0.0), Cell::new(0.0), RefCell::new(Vec::new()));
    let work = |ms: f64, cpu_ms: f64| {
        clock.set(clock.get() + ms);
        cpu.set(cpu.get() + cpu_ms);
    };
    let timers = || YieldTimers {
        now_ms: Box::new(|| clock.get()),
        cpu_ms: Box::new(|| cpu.get()),
        sleep_ms: Box::new(|ms| {
            waits.borrow_mut().push(ms);
            clock.set(clock.get() + ms);
        }),
    };
    let mut scan = Yielder::new(SCAN_REST_RATIO, timers());
    let mut pause_after = |ms: f64, cpu_ms: f64| {
        work(ms, cpu_ms);
        scan.pause();
        waits.borrow().clone()
    };
    assert_eq!(pause_after(10.0, 10.0), [0.0; 0]);
    assert_eq!(pause_after(15.0, 15.0), [75.0]);
    // The work counts from the end of the last wait, with the CPU time of all threads.
    assert_eq!(pause_after(30.0, 50.0), [75.0, 150.0]);
    // A long blocking step adds one short rest only.
    assert_eq!(pause_after(5000.0, 5000.0), [75.0, 150.0, 200.0]);
    let mut fast = Yielder::new(0.0, timers());
    work(100.0, 100.0);
    fast.pause();
    assert_eq!(waits.borrow().len(), 3);
}

/// The default timers: the CPU time grows with work on another thread too, and the rest follows it.
#[test]
fn the_cpu_time_of_the_process_counts_all_threads() {
    let timers = YieldTimers::default();
    let before = (timers.cpu_ms)();
    let work = || {
        let start = std::time::Instant::now();
        while start.elapsed().as_millis() < 60 {
            std::hint::spin_loop();
        }
    };
    std::thread::spawn(work).join().unwrap();
    assert!((timers.cpu_ms)() - before >= 15.0);
}

#[test]
fn the_cache_keeps_its_tier_start_and_is_dropped_for_another_one() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = at(&dir, "rollout.jsonl");
    fs::write(&transcript, lines(&[turn("gpt-test-1"), count((300_000, 20), (300_000, 20), 1000)])).unwrap();
    let (entry, _) = scan(&transcript, None, FileApp::Codex, Some(0.0));
    assert_eq!(entry.records.iter().map(|record| &*record.model).collect::<Vec<_>>(), ["gpt-test-1[272k+]"]);
    let cache = ScanCache::from_iter([(path_key(&transcript), entry)]);
    let from = ms("2026-10-20T10:00:00Z");
    let encoded = encode_scan_cache(&cache, Some(from));
    assert!(encoded.starts_with(&format!("{{\"version\":3,\"t\":{from},")));
    assert_eq!(decode_scan_cache(&encoded, Some(from)).unwrap(), cache);
    assert!(decode_scan_cache(&encoded, Some(0.0)).unwrap().is_empty());
    assert!(decode_scan_cache(&encoded, None).unwrap().is_empty());
    assert!(decode_scan_cache(&encoded.replacen(&format!("\"t\":{from},"), "", 1), Some(from)).unwrap().is_empty());
    let file = at(&dir, "cache/usage-cache.json.gz");
    save_usage_cache(&file, &cache, Platform::CURRENT, Some(from)).unwrap();
    assert_eq!(load_usage_cache(&file, Platform::CURRENT, Some(from)).unwrap(), cache);
    assert!(load_usage_cache(&file, Platform::CURRENT, Some(from + 3_600_000.0)).unwrap().is_empty());
}

#[test]
fn a_grown_file_resumes_only_when_the_64_bytes_before_its_offset_ending_in_a_newline_did_not_change() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "rollout.jsonl");
    let first = lines(&[turn("gpt-test-1"), count((100, 20), (100, 20), 1000)]);
    fs::write(&file, &first).unwrap();
    let (entry, _) = codex(&file, None);
    assert_eq!(entry.tail.as_ref().unwrap().length, 64);
    // Same first bytes and the same length before the offset, but the last line before it changed (output 20 -> 29), then growth.
    let changed = lines(&[turn("gpt-test-1"), count((100, 29), (100, 29), 1000)]);
    assert_eq!(changed.len(), first.len());
    fs::write(&file, format!("{changed}{}\n", count((10, 5), (110, 34), 2000))).unwrap();
    let (rescanned, _) = codex(&file, Some(&entry));
    assert_eq!(sum(&rescanned), 34.0);
    // An old entry with no tail guard is read again from 0 one time; then it resumes.
    let old = Arc::new(ScanEntry { tail: None, ..(*rescanned).clone() });
    append(&file, &format!("{}\n", count((10, 1), (120, 35), 3000)));
    let (again, bytes_read) = codex(&file, Some(&old));
    // The whole file, then the new head guard.
    assert_eq!(bytes_read, fs::metadata(&file).unwrap().len() as usize + 64);
    assert_eq!(sum(&again), 35.0);
    let line = format!("{}\n", count((10, 2), (130, 37), 4000));
    append(&file, &line);
    let (resumed, bytes_read) = codex(&file, Some(&again));
    assert_eq!(sum(&resumed), 37.0);
    assert_eq!(bytes_read, 2 * 64 + line.len());
    // A saved offset whose byte before it is not a newline is read again from 0, even with a matching tail hash.
    let cut = again.offset as usize - 1;
    let bytes = fs::read(&file).unwrap();
    let hash: String = Sha256::digest(&bytes[cut - 64..cut])[..16].iter().map(|byte| format!("{byte:02x}")).collect();
    let tail = Some(TailGuard { length: 64, hash });
    let broken = Arc::new(ScanEntry { offset: cut as u64, tail, records: Vec::new(), ..(*again).clone() });
    assert_eq!(sum(&codex(&file, Some(&broken)).0), 37.0);
}

#[test]
fn a_cache_saved_before_a_format_got_a_new_version_drops_only_the_entries_of_that_format() {
    let codex = made_up_entry(FileApp::Codex, codex_state(), record(1, "gpt-test-1", 4, None));
    let state = ReaderState::Pi(PiScanState { model: "model-test".into() });
    let pi = made_up_entry(FileApp::Pi, state, record(1, "model-test", 4, Some("key")));
    let cache = ScanCache::from_iter([(path_key("codex"), Arc::new(codex)), (path_key("pi"), Arc::new(pi))]);
    let mut document: Value = serde_json::from_str(&encode_scan_cache(&cache, None)).unwrap();
    assert_eq!(document["fv"], json!({ "codex": 1, "claude": 1, "grok": 1, "pi": 2 }));
    let decode = |document: &Value| decode_scan_cache(&document.to_string(), None).unwrap();
    assert_eq!(decode(&document), cache);
    let mut old = document.clone();
    old.as_object_mut().unwrap().remove("fv");
    assert_eq!(decode(&old).keys().collect::<Vec<_>>(), [&path_key("codex")]);
    // A bad tail guard drops the entry.
    document["files"][path_key("codex")]["tl"] = 9.into();
    assert_eq!(decode(&document).keys().collect::<Vec<_>>(), [&path_key("pi")]);
}

#[test]
fn a_missing_damaged_or_invalid_sessions_file_gives_none() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "usage/usage-sessions.json.gz");
    let load = || load_usage_sessions(&file, Platform::CURRENT);
    assert_eq!(load(), None);
    let part = |session: Option<&str>| Part {
        app: "codex".into(),
        model: "gpt-test-1".into(),
        at_ms: 900_000.0 * 7.0,
        tokens: tokens(1, 2, 3, 4),
        key: None,
        session: session.map(Into::into),
    };
    let encoded = encode_usage_sessions(&[part(Some("a")), part(None), part(Some("b"))]);
    save_usage_sessions(&file, &encoded, Platform::CURRENT).unwrap();
    assert_eq!(load(), Some(vec![part(Some("a")), part(Some("b"))]));
    let other_version = encoded.replacen("\"version\":1", "\"version\":2", 1);
    let invalid_part = encoded.replacen("[0,0,0,7,", "[0,0,0,-1,", 1);
    assert!(other_version != encoded && invalid_part != encoded);
    for bytes in [b"not gzip".to_vec(), gzip(&other_version), gzip(&invalid_part)] {
        write_private(&file, &bytes);
        assert_eq!(load(), None);
    }
}

/// A power cut can cut the plain file of an older ASB at each byte, also after the backslash of a text.
#[test]
fn a_cut_cache_or_sessions_text_is_no_json_at_each_length() {
    let dir = tempfile::tempdir().unwrap();
    let entry = made_up_entry(FileApp::Codex, codex_state(), record(1, "a \\ \"b\" \u{1f600}", 5, Some("k\"")));
    let cache = ScanCache::from([(path_key("a"), Arc::new(entry))]);
    let encoded = encode_scan_cache(&cache, None);
    let sessions = encode_usage_sessions(&[Part {
        app: "codex".into(),
        model: "a \\ \"b\"".into(),
        at_ms: 0.0,
        tokens: tokens(1, 2, 3, 4),
        key: None,
        session: Some("s\"".into()),
    }]);
    assert!(encoded.contains(r#"\\ \"b\""#) && sessions.contains(r#"\\ \"b\""#));
    for (end, _) in encoded.char_indices() {
        assert!(decode_scan_cache(&encoded[..end], None).unwrap().is_empty(), "{}", &encoded[..end]);
    }
    for (end, _) in sessions.char_indices() {
        assert_eq!(decode_usage_sessions(&sessions[..end]), None, "{}", &sessions[..end]);
    }
    let file = at(&dir, "usage/usage-cache.json.gz");
    let cut = &encoded[..encoded.find('\\').unwrap() + 1];
    write_private(file.strip_suffix(".gz").unwrap(), cut.as_bytes());
    assert!(load(&file).is_empty());
    write_private(&file, &gzip(cut));
    assert!(load(&file).is_empty());
}
