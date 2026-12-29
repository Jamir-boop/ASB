//! `test/agy-chat.test.mjs`: the reader. The path rule of f) and the row of i) are also in `part_agy_mcode`; the board rows of i), and j), the chat
//! routes, are in later parts.

use std::fs;

use asb_core::chat::agy::{AgyTranscript, read_agy_chat, read_agy_chat_reply};
use asb_core::chat::page::{ChatPage, ChatReply};
use asb_core::path;
use asb_core::platform::Platform;
use serde_json::{Value, json};

use super::{PLAIN, TOOLS, append, assert_hidden, before, field, iso, jsonl, limit, ms, roles, valid, write};
use crate::support::at;

const ID: &str = "11111111-2222-4333-8444-555555555555";
const OTHER_ID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

struct Fixture {
    folder: tempfile::TempDir,
    logs: String,
    file: String,
}

fn fixture(id: &str) -> Fixture {
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().to_str().unwrap();
    let logs = path::join(&[home, ".gemini", "antigravity-cli", "brain", id, ".system_generated", "logs"]);
    fs::create_dir_all(&logs).unwrap();
    Fixture { file: path::join(&[&logs, "transcript.jsonl"]), folder, logs }
}

impl Fixture {
    fn transcript<'a>(&'a self, file: &'a str, id: &'a str) -> AgyTranscript<'a> {
        let home = self.folder.path().to_str().unwrap();
        AgyTranscript { path: file, conversation_id: Some(id), home, platform: Platform::CURRENT }
    }

    fn read(&self, options: &asb_core::chat::page::ChatOptions) -> ChatPage {
        valid(read_agy_chat(&self.transcript(&self.file, ID), options).unwrap())
    }
}

fn step(second: usize, source: &str, kind: &str, extra: Value) -> Value {
    let mut step =
        json!({ "step_index": second, "created_at": iso(second), "status": "DONE", "source": source, "type": kind });
    step.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    step
}

fn user(second: usize, content: &str) -> Value {
    step(second, "USER_EXPLICIT", "USER_INPUT", json!({ "content": content }))
}

fn request(second: usize, text: &str) -> Value {
    user(second, &format!("<USER_REQUEST>{text}</USER_REQUEST>"))
}

fn model(second: usize, extra: Value) -> Value {
    step(second, "MODEL", "PLANNER_RESPONSE", extra)
}

#[test]
fn a_user_text_keeps_only_the_first_user_request_inner_text_and_drops_metadata_and_settings_tags() {
    let fixture = fixture(ID);
    write(
        &fixture.file,
        [
            user(
                1,
                "<USER_REQUEST>\n  Check the build.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>META_SECRET_1</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>SETTING_SECRET_2</USER_SETTINGS_CHANGE>",
            ),
            user(2, "<USER_REQUEST>First block.</USER_REQUEST><USER_REQUEST>Second block.</USER_REQUEST>"),
        ],
    );
    let turn = |text, second| json!({ "role": "user", "text": text, "atMs": ms(second), "cut": false });
    let wanted = json!({ "turns": [turn("Check the build.", 1), turn("First block.", 2)], "more": false });
    assert_eq!(fixture.read(&PLAIN).to_value(), wanted);
}

#[test]
fn b_peer_headers_phone_sender_turns_and_phone_attachment_lines_match_the_codex_reader_rules() {
    let fixture = fixture(ID);
    let long_name = "𝄞".repeat(200);
    let phone_body = "[Sent from the owner's phone (Pixel) through ASB.]\nAttached file: /tmp/made-up/report.png (report.png, 2 KB)\nPlease inspect this.";
    let peer = |second, sender: &str, body: &str| {
        request(second, &format!("\n[ASB Bridge peer message{sender}. Reply with send_message.]\n{body}\n"))
    };
    write(
        &fixture.file,
        [
            peer(1, " from Desk Peer, sessionId ses-1", "Hello from desk."),
            peer(2, " inp_42 from Build Bot, sessionId ses-2", "Line one.\nLine two."),
            peer(3, " from sessionId ses-3", "No name body."),
            peer(4, &format!(" from {long_name}, sessionId ses-4"), "Long name."),
            request(5, "\n[ASB Bridge peer message not-a-valid-header]\nFake header body.\n"),
            peer(6, " from Phone, sessionId p-1", phone_body),
            peer(7, " from Phone-2, sessionId p-2", "Plain without phone line."),
        ],
    );
    let plain = fixture.read(&PLAIN);
    assert_eq!(field(&plain, "role"), ["peer", "peer", "peer", "peer", "user", "peer", "peer"]);
    assert_eq!(
        field(&plain, "name"),
        ["Desk Peer", "Build Bot", "sessionId ses-3", &"𝄞".repeat(128), "-", "Phone", "Phone-2"]
    );
    let phones: Vec<_> = plain.turns.iter().map(|turn| turn["fromPhone"] == true).collect();
    assert_eq!(phones, [false, false, false, false, false, true, true]);
    assert_hidden(&plain, &["/tmp/made-up/", "attachments"]);
    assert!(field(&plain, "text")[5].contains("Attached file: report.png (2 KB)"));
    let with_tools = fixture.read(&TOOLS);
    assert_eq!(with_tools.turns[5]["attachments"], json!([{ "name": "report.png", "size": 2048 }]));
    assert_hidden(&with_tools, &["/tmp/made-up/"]);
}

#[test]
fn c_to_e_assistant_text_hidden_thinking_tool_items_only_with_tools_without_args_and_skipped_record_types() {
    let fixture = fixture(ID);
    let call = |name: &str| json!({ "name": name, "args": { "CommandLine": "echo HIDDEN_TOOL_ARGS_MARKER_992" } });
    write(
        &fixture.file,
        [
            step(1, "SYSTEM", "SYSTEM_MESSAGE", json!({ "content": "SYSTEM_ONLY" })),
            user(2, "No request tag here so skip this line."),
            request(3, "Run checks."),
            model(
                4,
                json!({ "thinking": "Internal reasoning HIDDEN_THINKING_MARKER_991", "content": "Running checks now.",
            "tool_calls": [call("run_command"), call("read_file")] }),
            ),
            step(
                5,
                "SYSTEM",
                "GENERIC",
                json!({ "content": "HIDDEN_GENERIC_RESULT_993", "media": [{ "path": "/tmp/x.png" }] }),
            ),
            step(6, "SYSTEM", "CHECKPOINT", json!({ "content": "CHECKPOINT_ONLY" })),
            step(7, "MODEL", "UNKNOWN_FUTURE_TYPE", json!({ "content": "UNKNOWN_ONLY" })),
            model(8, json!({ "status": "RUNNING", "tool_calls": [call("edit_file")] })),
            model(9, json!({ "status": "ERROR", "tool_calls": [call("write_file")] })),
            model(
                10,
                json!({ "status": "CANCELED", "content": "Stopped cleanly.", "tool_calls": [call("search_web")] }),
            ),
        ],
    );
    append(&fixture.file, "{not valid json at all\n");
    let turn = |role, text, second| json!({ "role": role, "text": text, "atMs": ms(second), "cut": false });
    let hidden = ["HIDDEN_", "SYSTEM_ONLY", "CHECKPOINT_ONLY", "UNKNOWN_ONLY"];
    let plain = fixture.read(&PLAIN);
    assert_eq!(
        plain.turns,
        [
            turn("user", "Run checks.", 3),
            turn("assistant", "Running checks now.", 4),
            turn("assistant", "Stopped cleanly.", 10)
        ]
    );
    assert!(!plain.more);
    assert_hidden(&plain, &hidden);
    assert_hidden(&plain, &["run_command"]);
    let with_tools = fixture.read(&TOOLS);
    assert_hidden(&with_tools, &hidden);
    let tool = |name, state, second| json!({ "role": "tool", "name": name, "label": name, "state": state, "atMs": ms(second) });
    let tools: Vec<_> = with_tools.turns.iter().filter(|turn| turn["role"] == "tool").cloned().collect();
    assert_eq!(
        tools,
        [
            tool("run_command", "done", 4),
            tool("read_file", "done", 4),
            tool("edit_file", "running", 8),
            tool("write_file", "failed", 9),
            tool("search_web", "stopped", 10)
        ]
    );
}

#[test]
fn f_reads_transcript_jsonl_for_a_transcript_full_path_and_refuses_other_ids_paths_outside_brain_links_folders_and_relative_paths()
 {
    let fixture = fixture(ID);
    write(&fixture.file, [request(1, "Valid turn.")]);
    let full = path::join(&[&fixture.logs, "transcript_full.jsonl"]);
    write(&full, [request(1, "Full file.")]);
    let outside = at(&fixture.folder, "transcript.jsonl");
    write(&outside, [request(1, "Outside.")]);
    // The Windows rules skip the POSIX uid check.
    let windows = AgyTranscript { platform: Platform::Windows, ..fixture.transcript(&fixture.file, ID) };
    assert_eq!(read_agy_chat(&windows, &PLAIN).unwrap().turns.len(), 1);
    // The hook's transcript_full.jsonl path reads the sibling transcript.jsonl, never the full file.
    let via_full = read_agy_chat(&fixture.transcript(&full, ID), &PLAIN).unwrap();
    assert_eq!(roles(&via_full), ["user: Valid turn."]);
    let refused = |fixture: &Fixture, file: &str, id: &str| {
        let error = read_agy_chat(&fixture.transcript(file, id), &PLAIN).unwrap_err();
        assert_eq!(error.to_string(), "No chat for this session.", "{file}");
    };
    refused(&fixture, &fixture.file, OTHER_ID);
    refused(&fixture, &outside, ID);
    refused(&fixture, &path::join(&[&fixture.logs, "other.jsonl"]), ID);
    let relative = format!(".gemini/antigravity-cli/brain/{ID}/.system_generated/logs/transcript.jsonl");
    refused(&fixture, &relative, ID);
    let folder = self::fixture(OTHER_ID);
    fs::create_dir(&folder.file).unwrap();
    refused(&folder, &folder.file, OTHER_ID);
    #[cfg(unix)]
    {
        let link = self::fixture(OTHER_ID);
        std::os::unix::fs::symlink(&outside, &link.file).unwrap();
        refused(&link, &link.file, OTHER_ID);
    }
}

#[test]
fn g_paging_with_before_and_the_8_mib_tail_cap_return_newest_turns_and_page_older_turns_cleanly() {
    let fixture = fixture(ID);
    let filler = jsonl([step(1, "SYSTEM", "GENERIC", json!({ "content": "F".repeat(1024 * 256) }))]);
    let turns = (1..=45).map(|number| request(number, &format!("Turn {number}")));
    // An early turn before more than 8 MiB of filler, and the 45 newest turns after it.
    fs::write(&fixture.file, jsonl([request(0, "Very old turn.")]) + &filler.repeat(33) + &jsonl(turns)).unwrap();
    assert!(fs::metadata(&fixture.file).unwrap().len() > 8 * 1024 * 1024);
    let first = fixture.read(&limit(20));
    assert!(first.more && first.older.is_some());
    assert_eq!(field(&first, "text"), super::numbered(26, 20));
    let second = fixture.read(&asb_core::chat::page::ChatOptions { limit: 20, ..before(&first) });
    assert_eq!(field(&second, "text"), super::numbered(6, 20));
    assert!(second.older.is_some());
}

#[test]
fn h_the_reply_gives_304_on_a_matching_etag_and_200_with_a_new_etag_after_an_append() {
    let fixture = fixture(ID);
    write(&fixture.file, [request(1, "Initial prompt.")]);
    let thread_id = format!("agy:{ID}");
    // The ID of the row counts when the caller gives none.
    let transcript = AgyTranscript { conversation_id: None, ..fixture.transcript(&fixture.file, ID) };
    let read = |if_none_match: &str| read_agy_chat_reply(&transcript, &thread_id, &PLAIN, if_none_match).unwrap();
    let ChatReply::Page { etag: Some(etag), page } = read("") else { panic!("no page") };
    assert_eq!(roles(&page), ["user: Initial prompt."]);
    assert_eq!(read(&etag), ChatReply::NotModified { etag: etag.clone() });
    append(&fixture.file, &jsonl([model(2, json!({ "content": "Appended reply." }))]));
    let ChatReply::Page { etag: new, page } = read(&etag) else { panic!("no page") };
    assert_ne!(new, Some(etag));
    assert_eq!(roles(&page), ["user: Initial prompt.", "assistant: Appended reply."]);
    let other = read_agy_chat_reply(&transcript, &format!("agy:{OTHER_ID}"), &PLAIN, "").unwrap_err();
    assert_eq!(other.to_string(), "No chat for this session.");
}
