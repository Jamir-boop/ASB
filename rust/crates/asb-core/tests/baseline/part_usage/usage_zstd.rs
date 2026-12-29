//! `test/usage-zstd.test.mjs`: the compressed rollouts, without the parts of the service.

use std::fs;
use std::sync::Arc;

use asb_core::data_cache::{StatSignature, path_signature};
use asb_core::usage::scan::{FileApp, scan_file};
use serde_json::json;

use super::{counts, scan};
use crate::support::at;

const TIME: &str = "2026-10-20T10:00:00Z";

fn rollout(output: i64) -> String {
    let usage =
        json!({ "input_tokens": 10, "cached_input_tokens": 3, "output_tokens": output, "total_tokens": 10 + output });
    let info = json!({ "last_token_usage": usage, "total_token_usage": usage });
    let lines = [
        json!({ "type": "turn_context", "timestamp": TIME, "payload": { "model": "gpt-test" } }),
        json!({ "type": "event_msg", "timestamp": TIME, "payload": { "type": "token_count", "info": info } }),
    ];
    lines.map(|line| line.to_string()).join("\n")
}

fn compressed(text: &str) -> Vec<u8> {
    zstd::encode_all(text.as_bytes(), 3).unwrap()
}

#[test]
fn compressed_records_match_plain_records_including_a_final_unterminated_line() {
    let dir = tempfile::tempdir().unwrap();
    let (plain, archive) = (at(&dir, "a.jsonl"), at(&dir, "a.jsonl.zst"));
    fs::write(&plain, format!("{}\n", rollout(5))).unwrap();
    let bytes = compressed(&rollout(5));
    fs::write(&archive, &bytes).unwrap();
    let (first, _) = scan(&plain, None, FileApp::Codex, None);
    let (second, bytes_read) = scan(&archive, None, FileApp::Codex, None);
    assert_eq!((&second.records, &second.state), (&first.records, &first.state));
    assert_eq!(second.offset, bytes.len() as u64);
    assert_eq!(second.guard_length, bytes.len().min(64));
    assert_eq!(second.tail, None);
    assert_eq!(bytes_read, bytes.len() + second.guard_length);
    let (unchanged, bytes_read) = scan(&archive, Some(&second), FileApp::Codex, None);
    assert!(Arc::ptr_eq(&unchanged, &second) && bytes_read == 0);
    fs::write(&archive, compressed(&rollout(700))).unwrap();
    let (changed, bytes_read) = scan(&archive, Some(&second), FileApp::Codex, None);
    assert_eq!(counts(&changed)[0].output, 700.0);
    assert!(bytes_read > 0);
    assert_eq!(counts(&second)[0].output, 5.0);
}

#[test]
fn streaming_pauses_between_decompressed_chunks_and_handles_an_input_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "many.jsonl.zst");
    // About 4 MB of text: more than two decompressed chunks of 1 MiB.
    let filler = json!({ "type": "user", "text": "synthetic ".repeat(1000) }).to_string();
    fs::write(&file, compressed(&format!("{}\n{}", vec![filler; 400].join("\n"), rollout(9)))).unwrap();
    let info = path_signature(&file).unwrap();
    let mut pauses = 0;
    let entry = scan_file(&file, &info, None, FileApp::Codex, None, &mut 0, &mut || pauses += 1).unwrap();
    assert!(pauses > 2);
    assert_eq!(counts(&entry)[0].output, 9.0);
    let missing = at(&dir, "missing.jsonl.zst");
    assert!(scan_file(&missing, &info, None, FileApp::Codex, None, &mut 0, &mut || {}).is_err());
}

/// The results of Node.js 24 for the same bytes: only the first frame counts, the bytes after it are ignored, and a stream that is cut or
/// empty is an error.
#[test]
fn frames_and_damaged_streams_are_read_as_in_node() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "a.jsonl.zst");
    let result = |bytes: &[u8]| {
        fs::write(&file, bytes).unwrap();
        let info = StatSignature { size: bytes.len() as f64, ..StatSignature::default() };
        let entry = scan_file(&file, &info, None, FileApp::Codex, None, &mut 0, &mut || {}).ok()?;
        Some(counts(&entry).iter().map(|tokens| tokens.output).collect::<Vec<_>>())
    };
    let frame = compressed(&rollout(5));
    assert_eq!(result(&frame), Some(vec![5.0]));
    let other = compressed(&format!("\n{}", rollout(7)));
    for (rest, name) in [(&other[..], "frame"), (b"garbage", "garbage"), (&[0; 9], "zeros"), (b"g", "one byte")] {
        assert_eq!(result(&[&frame, rest].concat()), Some(vec![5.0]), "{name}");
    }
    // A skippable frame is the first frame.
    let skippable = [&[0x50, 0x2a, 0x4d, 0x18, 2, 0, 0, 0, 1, 1][..], &frame].concat();
    assert_eq!(result(&skippable), Some(vec![]));
    for bytes in [&frame[..frame.len() - 3], &frame[..2], &[], b"broken", b"not zstd at all"] {
        assert_eq!(result(bytes), None, "{bytes:?}");
    }
}

/// Another program writes the file between the listing of the folder and the read.
#[test]
fn a_file_that_was_empty_at_the_listing_counts_when_it_is_complete_at_the_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "a.jsonl.zst");
    let listed = |size| StatSignature { size, ..StatSignature::default() };
    let read = |size| scan_file(&file, &listed(size), None, FileApp::Codex, None, &mut 0, &mut || {});
    fs::write(&file, []).unwrap();
    assert!(read(0.0).is_err() && read(1.0).is_err(), "an empty file is an error");
    fs::write(&file, compressed(&rollout(5))).unwrap();
    let entry = read(0.0).unwrap();
    assert_eq!(counts(&entry)[0].output, 5.0);
    // The entry has the size of the listing, so the next scan reads the file again.
    assert_eq!((entry.size, entry.offset, entry.guard_length), (0.0, 0, 0));
}
