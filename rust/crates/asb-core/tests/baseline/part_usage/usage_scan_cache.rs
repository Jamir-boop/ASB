use std::cell::{Cell, RefCell};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use asb_core::js;
use asb_core::platform::Platform;
use asb_core::safe_file::write_private_file;
use asb_core::usage::Part;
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
    load_usage_cache(file, Platform::CURRENT, None)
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
    let keys: Vec<_> = document["files"].as_array().unwrap().iter().map(|file| &file[0]).collect();
    assert_eq!(keys, [&*path_key(&transcript), &path_key(&claude)]);
    assert_eq!(load(&file), cache);
    assert_eq!(asb_core::folder::read_dir_sorted(folder).unwrap().len(), 1, "no temporary file is left");
}

/// The form of ASB 2.0.0 and before, and then the present form with another version.
#[test]
fn a_cache_of_an_older_form_or_version_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "usage/usage-cache.json.gz");
    let old = r#"{"version":3,"t":0,"fv":{"codex":1,"claude":1,"grok":1,"pi":2},"models":["claude-test-5"],"files":{"KEY":{"s":10,"m":1.5,"o":10,"gl":1,"gh":"HASH","a":"claude","tl":10,"th":"HASH","cs":null,"r":[[1991666,0,10,1000,50,7,"key"]]}}}"#;
    write_private(&file, &gzip(&old.replace("KEY", &"a".repeat(64)).replace("HASH", &"b".repeat(32))));
    assert!(load_usage_cache(&file, Platform::CURRENT, Some(0.0)).is_empty());
    let cache = small_cache(&dir);
    save(&file, &cache);
    assert_eq!(load(&file), cache);
    // The same form with another version: the rules of a reader changed.
    let saved = gunzip(&fs::read(&file).unwrap());
    let other = saved.replacen("\"version\":4", "\"version\":3", 1);
    assert_ne!(other, saved);
    write_private(&file, &gzip(&other));
    assert!(load(&file).is_empty());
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
    // A file that is cut in the middle.
    save(&file, &cache);
    let bytes = fs::read(&file).unwrap();
    for end in [0, 5, bytes.len() / 2, bytes.len() - 1] {
        write_private(&file, &bytes[..end]);
        assert!(load(&file).is_empty(), "{end}");
    }
    save(&file, &cache);
    assert_eq!(load(&file), cache);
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
    let file = at(&dir, "usage/usage-cache.json.gz");
    save(&file, &cache);
    assert_eq!(load(&file), cache);
}

/// The timer of Node.js that keeps the event loop alive has no port: the rest is a sleep of the scan thread.
#[test]
fn the_scan_yielder_rests_3_times_the_cpu_time_of_its_work_at_most_200_ms_and_without_a_rest_ratio_it_does_not_wait() {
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
    let file = at(&dir, "cache/usage-cache.json.gz");
    save_usage_cache(&file, &cache, Platform::CURRENT, Some(from)).unwrap();
    assert_eq!(load_usage_cache(&file, Platform::CURRENT, Some(from)), cache);
    assert!(load_usage_cache(&file, Platform::CURRENT, Some(from + 3_600_000.0)).is_empty());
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
    let invalid_part = encoded.replacen("[0,0,0,7,", "[0,0,9,7,", 1);
    assert!(other_version != encoded && invalid_part != encoded);
    for bytes in [b"not gzip".to_vec(), gzip(&other_version), gzip(&invalid_part)] {
        write_private(&file, &bytes);
        assert_eq!(load(), None);
    }
}
