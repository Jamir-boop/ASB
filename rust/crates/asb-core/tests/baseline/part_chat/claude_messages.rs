//! `test/claude-messages.test.mjs`. The two sources of a test with the same folder are the case that a folder is read once.

use asb_core::limits::MESSAGE_TEXT_LIMIT;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use asb_core::activity::ActivitySource;
use asb_core::activity::claude_messages::{ClaudeMessage, ClaudeMessages, ClaudeMessagesOptions};
use asb_core::data_cache::path_signature;
use asb_core::js;
use serde_json::{Value, json};

use super::{append, jsonl, write};
use crate::support::at;

/// 2026-10-20T12:30:00Z
pub const NOW_MS: i64 = 1_792_499_400_000;
const DAY_MS: i64 = 86_400_000;

pub fn uuid(number: usize) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

pub fn iso(at_ms: i64) -> String {
    js::to_iso_string(at_ms as f64).unwrap()
}

fn send_to(id: &str, name: &str, to: &str, message: &str) -> Value {
    let content = json!([{ "type": "tool_use", "name": name, "id": id, "input": { "to": to, "message": message } }]);
    json!({ "type": "assistant", "sessionId": uuid(1), "timestamp": iso(NOW_MS - 1000), "message": { "content": content } })
}

fn sent(id: &str) -> Value {
    send_to(id, "SendMessage", "beta-helper", "Synthetic body.")
}

fn envelope(body: &str) -> String {
    format!("<cross-session-message from=\"local_{}\" name=\"alpha-main\">\n{body}\n</cross-session-message>", uuid(1))
}

fn received(id: &str, body: &str) -> Value {
    let content = format!("Another session sent this:\n{}\n\nA synthetic permission note.", envelope(body));
    json!({ "type": "user", "isMeta": true, "uuid": id, "sessionId": uuid(2), "timestamp": iso(NOW_MS), "message": { "content": content } })
}

struct Fixture {
    folder: tempfile::TempDir,
    root: String,
    project: String,
    file: String,
    state_file: String,
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let (root, state_file) = (at(&folder, "projects"), at(&folder, "private/claude-message-cache.json"));
        let project = at(&root, "synthetic-project");
        fs::create_dir_all(&project).unwrap();
        Self { file: at(&project, &format!("{}.jsonl", uuid(1))), root, project, state_file, folder }
    }

    fn options(&self, state_file: &str) -> ClaudeMessagesOptions {
        let options = ClaudeMessagesOptions::new(self.folder.path().to_str().unwrap(), state_file);
        ClaudeMessagesOptions { now: Box::new(|| NOW_MS), ..options }
    }

    /// A reader with no saved cache.
    fn reader(&self) -> ClaudeMessages {
        ClaudeMessages::new(self.options(""))
    }

    fn saved_reader(&self) -> ClaudeMessages {
        ClaudeMessages::new(self.options(&self.state_file))
    }

    fn sources(&self) -> [ActivitySource; 2] {
        [self.root.clone(), format!("{}/.", self.root)].map(|projects_dir| source(true, &projects_dir))
    }

    fn records(&self, reader: &ClaudeMessages, since_ms: i64) -> Vec<ClaudeMessage> {
        reader.records(&self.sources(), since_ms as f64)
    }
}

fn source(enabled: bool, projects_dir: &str) -> ActivitySource {
    ActivitySource {
        enabled,
        provider: "claude-desktop-code".into(),
        projects_dir: projects_dir.into(),
        ..ActivitySource::default()
    }
}

fn set_time(file: &str, at_ms: i64) {
    let time = UNIX_EPOCH + Duration::from_millis(at_ms as u64);
    fs::OpenOptions::new().write(true).open(file).unwrap().set_modified(time).unwrap();
}

fn ids(rows: &[ClaudeMessage]) -> Vec<&str> {
    rows.iter().map(|row| row.id.as_str()).collect()
}

fn text_length(file: &str) -> u64 {
    fs::metadata(file).unwrap().len()
}

#[test]
fn sends_accept_all_tool_name_forms_and_skip_subagents_empty_bodies_and_copied_api_records() {
    let fixture = Fixture::new();
    let named = |id: &str, name: &str| send_to(id, name, "beta-helper", "Synthetic body.");
    let to = |id: &str, to: &str| send_to(id, "SendMessage", to, "Synthetic body.");
    let mut by_session = named("call-1", "mcp__ccd_session_mgmt__send_message");
    let input = by_session["message"]["content"][0]["input"].as_object_mut().unwrap();
    input.remove("to");
    input.insert("session_id".into(), format!("local_{}", uuid(2)).into());
    let copied = |id: &str, kind: &str| {
        let mut copied = sent(id);
        copied["type"] = kind.into();
        copied
    };
    write(
        &fixture.file,
        [
            sent("call-0"),
            by_session,
            named("call-2", "mcp__abc__def_SendMessage"),
            to("skip-main", "main"),
            to("skip-agent", "a0123456789abcdef"),
            send_to("skip-empty", "SendMessage", "beta-helper", " "),
            copied("skip-blob", "api-request-blob"),
            copied("skip-shape", "api-request-shape"),
            to("call-3", "uds:/run/user/1000/cc-socks/synthetic.sock"),
        ],
    );
    let subagents = at(&fixture.project, &format!("{}/subagents", uuid(1)));
    fs::create_dir_all(&subagents).unwrap();
    write(at(subagents, "agent-synthetic.jsonl"), [sent("skip-deep")]);

    let reader = fixture.reader();
    let rows = fixture.records(&reader, NOW_MS - 60_000);
    assert_eq!(ids(&rows), ["claude:call-0", "claude:call-1", "claude:call-2", "claude:call-3"]);
    assert_eq!(rows.iter().map(|row| row.label.as_str()).collect::<Vec<_>>(), ["beta-helper", "", "beta-helper", ""]);
    let targets: Vec<_> = rows.iter().map(|row| &row.to).collect();
    let session = format!("local_{}", uuid(2));
    assert_eq!(
        targets,
        ["beta-helper", session.as_str(), "beta-helper", "uds:"].map(Value::from).iter().collect::<Vec<_>>()
    );
    assert_eq!(reader.text(&rows[0]).unwrap(), "Synthetic body.");
}

#[test]
fn failed_result_forms_change_the_send_status_including_an_appended_result() {
    let fixture = Fixture::new();
    write(&fixture.file, [sent("failure-a"), sent("failure-b")]);
    let reader = fixture.reader();
    let status = |row: &ClaudeMessage| (row.status.name(), row.reason);
    assert_eq!(fixture.records(&reader, 0).iter().map(status).collect::<Vec<_>>(), [("accepted", ""); 2]);
    let result = |id: &str, content: &str| json!([{ "type": "tool_result", "tool_use_id": id, "content": content }]);
    append(
        &fixture.file,
        &jsonl([
            json!({ "type": "user", "toolUseResult": { "success": false }, "message": { "content": result("failure-a", "") } }),
            json!({ "type": "user", "message": { "content": result("failure-b", r#"{"success":false,"error":"Synthetic failure"}"#) } }),
        ]),
    );
    assert_eq!(fixture.records(&reader, 0).iter().map(status).collect::<Vec<_>>(), [("not-sent", "Not sent"); 2]);
}

#[test]
fn both_delivery_forms_strip_notes_preserve_the_last_closing_tag_and_reject_quoted_or_duplicate_records() {
    let fixture = Fixture::new();
    let incoming = received(&uuid(3), "One\n</cross-session-message>\nTwo");
    let prompt = format!(
        "  <cross-session-message from=\"uds:synthetic\" from-session=\"{}\" from-name=\" beta-helper \">\nQueued body.\n</cross-session-message>  ",
        uuid(5)
    );
    let attachment = json!({ "type": "attachment", "uuid": uuid(4), "timestamp": iso(NOW_MS),
        "attachment": { "type": "queued_command", "prompt": prompt } });
    let (mut queued, mut no_meta, mut quoted) =
        (incoming.clone(), received(&uuid(6), "Synthetic body."), received(&uuid(7), ""));
    queued["type"] = "queue-operation".into();
    no_meta["isMeta"] = false.into();
    quoted["message"]["content"] = format!("<quoted>\n{}", envelope("Synthetic body.")).into();
    write(&fixture.file, [incoming, attachment, queued, no_meta, quoted]);
    let reader = fixture.reader();
    let rows = fixture.records(&reader, 0);
    let senders: Vec<_> = rows.iter().map(|row| (row.from.as_str().unwrap().to_owned(), row.label.as_str())).collect();
    assert_eq!(senders, [(format!("local_{}", uuid(1)), "alpha-main"), (uuid(5), "beta-helper")]);
    let texts: Vec<_> = rows.iter().map(|row| reader.text(row).unwrap()).collect();
    assert_eq!(texts, ["One\n</cross-session-message>\nTwo", "Queued body."]);
}

#[test]
fn forked_ids_count_once_concurrent_requests_scan_once_and_unchanged_files_read_no_bytes() {
    let fixture = Fixture::new();
    let events = [sent("same-call"), received(&uuid(3), "Synthetic body.")];
    write(&fixture.file, events.clone());
    write(at(&fixture.project, &format!("{}.jsonl", uuid(9))), events);
    let reader = fixture.reader();
    let (first, second) = std::thread::scope(|scope| {
        let other = scope.spawn(|| fixture.records(&reader, 0));
        (fixture.records(&reader, 0), other.join().unwrap())
    });
    assert_eq!((first.len(), &first), (2, &second));
    let bytes = 2 * (text_length(&fixture.file) + 64);
    assert_eq!(reader.stats().read_bytes, bytes);
    fixture.records(&reader, 0);
    assert_eq!(reader.stats().read_bytes, bytes);
}

#[test]
fn append_reads_only_new_complete_lines_rewrite_rereads_and_text_checks_hashes_and_code_point_length() {
    let fixture = Fixture::new();
    let long = |message: &str| send_to("long-call", "SendMessage", "beta-helper", message);
    write(&fixture.file, [long(&"😀".repeat(2100))]);
    let reader = fixture.reader();
    let old = fixture.records(&reader, 0).remove(0);
    assert_eq!(reader.text(&old).unwrap(), format!("{}…", "😀".repeat(MESSAGE_TEXT_LIMIT - 1)));
    // The count of the messages, and the bytes that this read took.
    let read = || {
        let bytes = reader.stats().read_bytes;
        (fixture.records(&reader, 0).len(), reader.stats().read_bytes - bytes)
    };
    let appended = jsonl([sent("appended-call")]);
    append(&fixture.file, &appended[..appended.len() - 1]);
    assert_eq!(read(), (1, 64 + appended.len() as u64 - 1));
    append(&fixture.file, "\n");
    assert_eq!(read(), (2, 64 + appended.len() as u64));
    write(&fixture.file, [long("Changed body.")]);
    assert_eq!(reader.text(&old), None);
    assert_eq!(read(), (1, 64 + text_length(&fixture.file)));
}

#[test]
fn old_records_are_omitted_and_old_files_are_not_read() {
    let fixture = Fixture::new();
    write(&fixture.file, [sent("old-record")]);
    let reader = fixture.reader();
    assert_eq!(fixture.records(&reader, NOW_MS), []);
    set_time(&fixture.file, NOW_MS - 60_000);
    let bytes = reader.stats().read_bytes;
    assert_eq!(fixture.records(&reader, NOW_MS - 30_000), []);
    assert_eq!(reader.stats().read_bytes, bytes);
}

#[test]
fn default_root_uses_the_selected_home_and_disabled_sources_do_not_scan() {
    let fixture = Fixture::new();
    let project = at(&fixture.folder, ".claude/projects/synthetic-project");
    fs::create_dir_all(&project).unwrap();
    write(at(project, &format!("{}.jsonl", uuid(1))), [sent("default-call")]);
    let reader = fixture.reader();
    assert_eq!(reader.records(&[source(true, "")], 0.0).len(), 1);
    assert_eq!(reader.records(&[source(false, "")], 0.0), []);
}

#[test]
fn a_30_day_scan_survives_a_24_hour_request_without_rereading_retained_files() {
    let fixture = Fixture::new();
    let mut retained = sent("retained-call");
    retained["timestamp"] = iso(NOW_MS - 7 * DAY_MS).into();
    write(&fixture.file, [retained]);
    set_time(&fixture.file, NOW_MS - 7 * DAY_MS);
    write(at(&fixture.project, &format!("{}.jsonl", uuid(9))), [sent("recent-call")]);
    let reader = fixture.reader();
    let first = fixture.records(&reader, NOW_MS - 30 * DAY_MS);
    assert_eq!(first.len(), 2);
    let bytes = reader.stats().read_bytes;
    assert_eq!(ids(&fixture.records(&reader, NOW_MS - DAY_MS)), ["claude:recent-call"]);
    assert_eq!(fixture.records(&reader, NOW_MS - 30 * DAY_MS), first);
    assert_eq!(reader.stats().read_bytes, bytes);
}

#[test]
fn byte_marker_scans_handle_split_markers_and_candidate_lines_larger_than_three_chunks() {
    const CHUNK: usize = 1024 * 1024;
    let fixture = Fixture::new();
    let event = js::stringify(&sent("split-marker"));
    let marker_at = event.find("SendMessage").unwrap();
    let noise = jsonl([json!({ "type": "synthetic-noise", "padding": "x".repeat(CHUNK - marker_at - 45) })]);
    let padding = " ".repeat(CHUNK - marker_at - 4 - noise.len());
    let long = send_to("long-candidate", "SendMessage", "beta-helper", &"x".repeat(3 * CHUNK + 100));
    let data = format!("{noise}{padding}\n{event}\n{}", jsonl([long, received(&uuid(30), "After the long line.")]));
    assert_eq!(data.find("SendMessage"), Some(CHUNK - 3));
    fs::write(&fixture.file, data).unwrap();
    let reader = fixture.reader();
    let mut texts: Vec<_> =
        fixture.records(&reader, 0).into_iter().map(|row| (reader.text(&row).unwrap(), row.id)).collect();
    texts.sort();
    let wanted = [
        ("After the long line.".into(), format!("claude:{}", uuid(30))),
        ("Synthetic body.".into(), "claude:split-marker".into()),
        (format!("{}…", "x".repeat(MESSAGE_TEXT_LIMIT - 1)), "claude:long-candidate".into()),
    ];
    assert_eq!(texts, wanted);
}

#[test]
fn a_saved_scan_resumes_after_a_restart_reads_only_appended_bytes_and_saved_message_lines_and_keeps_no_names_or_bodies()
{
    let fixture = Fixture::new();
    let persisted = send_to("persisted", "SendMessage", "private-target-name", "Private message text.");
    write(&fixture.file, [persisted, received(&uuid(3), "Private incoming text.")]);
    let expected = fixture.records(&fixture.saved_reader(), 0);
    let document = fs::read_to_string(&fixture.state_file).unwrap();
    let folder = fixture.folder.path().file_name().unwrap().to_str().unwrap();
    for text in ["Private message text.", "Private incoming text.", "private-target-name", "alpha-main", folder] {
        assert!(!document.contains(text), "{text}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |file: &str| fs::metadata(file).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&fixture.state_file), mode(&at(&fixture.folder, "private"))), (0o600, 0o700));
    }
    let appended = jsonl([sent("new-call")]);
    append(&fixture.file, &appended);
    let reader = fixture.saved_reader();
    let rows = fixture.records(&reader, 0);
    assert_eq!(rows, fixture.records(&fixture.reader(), 0));
    assert_eq!(rows.iter().filter(|row| row.id != "claude:new-call").cloned().collect::<Vec<_>>(), expected);
    let stats = reader.stats();
    assert_eq!((stats.lines_read, stats.read_bytes - stats.line_bytes_read), (2, 64 + appended.len() as u64));
    assert_eq!((fixture.records(&reader, 0), reader.stats()), (rows, stats));
    let persisted = expected.iter().find(|row| row.id == "claude:persisted").unwrap();
    assert_eq!(reader.text(persisted).unwrap(), "Private message text.");
}

#[test]
fn a_saved_scan_resumes_after_a_restart_when_the_file_id_is_above_2_53_as_ntfs_can_give() {
    const FILE_ID: f64 = 1_152_921_504_606_851_072.0;
    let fixture = Fixture::new();
    let reader = || {
        let stat = |file: &str| {
            let mut stat = path_signature(file)?;
            stat.ino = FILE_ID;
            Ok(stat)
        };
        ClaudeMessages::new(ClaudeMessagesOptions { stat, ..fixture.options(&fixture.state_file) })
    };
    write(&fixture.file, [sent("persisted"), received(&uuid(3), "Synthetic incoming text.")]);
    fixture.records(&reader(), 0);
    let document = js::parse(&fs::read_to_string(&fixture.state_file).unwrap()).unwrap();
    let ids_of: Vec<_> =
        document["files"].as_object().unwrap().values().map(|entry| entry["signature"]["ino"].as_f64()).collect();
    assert_eq!(ids_of, [Some(FILE_ID)]);
    append(&fixture.file, &jsonl([sent("new-call")]));
    let reader = reader();
    let rows = fixture.records(&reader, 0);
    assert_eq!(ids(&rows), ["claude:new-call", "claude:persisted", &format!("claude:{}", uuid(3))]);
    assert_eq!(reader.stats().lines_read, 2);
}

#[test]
fn saved_scans_reread_a_rewritten_shrunk_or_replaced_file_and_ignore_broken_or_old_version_state() {
    let fixture = Fixture::new();
    let original = jsonl([sent("first-call"), sent("other-call")]);
    let start = || {
        fs::write(&fixture.file, &original).unwrap();
        fixture.records(&fixture.saved_reader(), 0);
    };
    let check = |change: &str| {
        let reader = fixture.saved_reader();
        assert_eq!(fixture.records(&reader, 0), fixture.records(&fixture.reader(), 0), "{change}");
        let stats = reader.stats();
        assert_eq!((stats.read_bytes, stats.lines_read), (text_length(&fixture.file) + 64, 0), "{change}");
    };
    for (change, body) in [
        ("rewrite", original.replace("Synthetic body.", "Different body.")),
        ("shrink", jsonl([sent("short-call")])),
        ("replace", format!("{original}{}", jsonl([sent("replacement-call")]))),
    ] {
        start();
        if change == "replace" {
            let new_file = format!("{}.new", fixture.file);
            fs::write(&new_file, body).unwrap();
            fs::rename(new_file, &fixture.file).unwrap();
        } else {
            fs::write(&fixture.file, body).unwrap();
        }
        set_time(&fixture.file, NOW_MS);
        check(change);
    }
    for change in ["broken", "version", "invalid-row"] {
        start();
        let state = match change {
            "broken" => "broken".into(),
            // The form of ASB 2.0.0 and before.
            "version" => {
                let entry = json!({ "size": 1, "offset": 1, "guardLength": 1, "ino": 1, "dev": 1, "mtimeMs": 1, "ctimeMs": 1,
                    "first": "a".repeat(16), "rows": [["claude:a", "out", 1, "accepted", "", "a".repeat(16), 0, 1]], "failed": [] });
                json!({ "version": 1, "files": { "a".repeat(64): entry } }).to_string()
            }
            _ => {
                let mut document = js::parse(&fs::read_to_string(&fixture.state_file).unwrap()).unwrap();
                for entry in document["files"].as_object_mut().unwrap().values_mut() {
                    entry["rows"][0]["offset"] = (-1).into();
                }
                js::stringify(&document)
            }
        };
        fs::write(&fixture.state_file, state).unwrap();
        check(change);
    }
}

#[test]
fn the_message_state_saves_changes_at_most_once_in_5_minutes_and_a_failed_save_keeps_the_changes_for_a_retry() {
    let fixture = Fixture::new();
    let (clock, logs) = (Arc::new(Mutex::new(NOW_MS)), Arc::new(Mutex::new(Vec::new())));
    let (now, log) = (clock.clone(), logs.clone());
    let reader = ClaudeMessages::new(ClaudeMessagesOptions {
        now: Box::new(move || *now.lock().unwrap()),
        log: Box::new(move |line| log.lock().unwrap().push(line.to_owned())),
        ..fixture.options(&fixture.state_file)
    });
    fs::create_dir_all(&fixture.state_file).unwrap();
    write(&fixture.file, [sent("initial")]);
    let read = || {
        fixture.records(&reader, 0);
        fs::read_to_string(&fixture.state_file).unwrap_or_default()
    };
    read();
    assert_eq!(*logs.lock().unwrap(), ["ASB cannot save its Claude message cache. It keeps the old file."]);
    fs::remove_dir(&fixture.state_file).unwrap();
    let first = read();
    assert!(!first.is_empty());
    append(&fixture.file, &jsonl([sent("appended")]));
    assert_eq!(read(), first);
    *clock.lock().unwrap() += 4 * 60_000;
    assert_eq!(read(), first);
    *clock.lock().unwrap() += 60_000;
    assert_ne!(read(), first);
}
