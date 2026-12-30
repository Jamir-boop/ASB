//! `test/codex-chat.test.mjs`, and the reader part of the two tests of `test/codex-chat-wiring.test.mjs` for the ETag and the cursor.

use std::fs;

use asb_core::chat::ChatError;
use asb_core::chat::codex::{read_codex_chat, read_codex_chat_reply};
use asb_core::chat::page::{ChatOptions, ChatPage, ChatReply};
use asb_core::js;
use asb_core::limits::{MAX_CHAT_REPLY_BYTES, MESSAGE_TEXT_LIMIT};
use serde_json::{Value, json};

use super::{PLAIN, TOOLS, append, assert_hidden, before, field, iso, jsonl, limit, ms, numbered, roles, valid, write};
use crate::support::at;

struct Fixture {
    _folder: tempfile::TempDir,
    file: String,
}

fn empty() -> Fixture {
    let folder = tempfile::tempdir().unwrap();
    Fixture { file: at(&folder, "synthetic.jsonl"), _folder: folder }
}

impl Fixture {
    fn new(records: impl IntoIterator<Item = Value>) -> Self {
        let fixture = empty();
        write(&fixture.file, records);
        fixture
    }

    fn packed(records: impl IntoIterator<Item = Value>) -> Self {
        let fixture = empty();
        fixture.pack(&jsonl(records));
        fixture
    }

    fn zst(&self) -> String {
        format!("{}.zst", self.file)
    }

    fn pack(&self, text: &str) {
        fs::write(self.zst(), zstd::bulk::compress(text.as_bytes(), 3).unwrap()).unwrap();
    }

    fn read(&self, options: &ChatOptions) -> ChatPage {
        valid(read_codex_chat(&self.file, options).unwrap())
    }
}

fn event(timestamp: impl Into<Value>, payload: Value) -> Value {
    json!({ "type": "event_msg", "timestamp": timestamp.into(), "payload": payload })
}

fn user(second: usize, message: impl Into<Value>) -> Value {
    event(iso(second), json!({ "type": "user_message", "message": message.into() }))
}

fn agent(second: usize, message: &str) -> Value {
    event(iso(second), json!({ "type": "agent_message", "message": message }))
}

/// The shape of Codex CLI 0.173.0: the chat text is in `event_msg` `item_completed` records.
fn item(second: usize, item: Value) -> Value {
    let payload = json!({ "type": "item_completed", "thread_id": "t-1", "turn_id": "u-1", "started_at_ms": 0, "completed_at_ms": 0, "item": item });
    event(iso(second), payload)
}

fn user_item(second: usize, text: &str) -> Value {
    let content = json!([{ "type": "text", "text": text, "text_elements": [] }]);
    item(second, json!({ "type": "UserMessage", "id": "i-1", "content": content }))
}

fn agent_item(second: usize, text: &str, phase: &str) -> Value {
    item(
        second,
        json!({ "type": "AgentMessage", "id": "i-2", "phase": phase, "content": [{ "type": "Text", "text": text }] }),
    )
}

fn turn(role: &str, text: &str, second: usize) -> Value {
    json!({ "role": role, "text": text, "atMs": ms(second), "cut": false })
}

fn bytes(page: &ChatPage) -> usize {
    js::stringify(&page.reply(&"x".repeat(512))).len()
}

fn tool_output(length: usize) -> Value {
    event(iso(1), json!({ "type": "tool_output", "text": "x".repeat(length) }))
}

#[test]
fn user_assistant_and_joined_assistant_turns_stay_in_order_with_at_ms_and_bad_timestamps_become_0() {
    let fixture = Fixture::new([
        user(1, "First prompt."),
        agent(2, "Part one."),
        event(iso(3), json!({ "type": "token_count", "total": 100 })),
        agent(4, ""),
        agent(5, "Part two."),
        event("not-a-timestamp", json!({ "type": "user_message", "message": "Bad time prompt." })),
        event(Value::Null, json!({ "type": "agent_message", "message": "Bad time reply." })),
    ]);
    let wanted = json!({ "turns": [
        turn("user", "First prompt.", 1),
        turn("assistant", "Part one.\n\nPart two.", 2),
        { "role": "user", "text": "Bad time prompt.", "atMs": 0, "cut": false },
        { "role": "assistant", "text": "Bad time reply.", "atMs": 0, "cut": false },
    ], "more": false });
    assert_eq!(js::stringify(&fixture.read(&PLAIN).to_value()), js::stringify(&wanted));
}

#[test]
fn peer_headers_with_name_input_id_session_id_only_fake_header_and_200_code_point_name_cut_to_128() {
    let message =
        |from: &str, body: &str| format!("[ASB Bridge peer message {from}. Reply with send_message.]\n{body}");
    let fake = "[ASB Bridge peer message not-a-valid-header]\nFake header body.";
    let fixture = Fixture::new([
        user(1, message("from Desk Peer, sessionId ses-1", "Hello from desk.")),
        user(2, message("inp_42 from Build Bot, sessionId ses-2", "Line one.\nLine two.")),
        user(3, message("from sessionId ses-3", "No name body.")),
        user(4, message(&format!("from {}, sessionId ses-4", "𝄞".repeat(200)), "Long name body.")),
        user(5, fake),
    ]);
    let peer = |second, name: &str, text: &str| json!({ "role": "peer", "name": name, "text": text, "atMs": ms(second), "cut": false });
    let reply = fixture.read(&PLAIN);
    assert_eq!(
        reply.turns,
        [
            peer(1, "Desk Peer", "Hello from desk."),
            peer(2, "Build Bot", "Line one.\nLine two."),
            peer(3, "sessionId ses-3", "No name body."),
            peer(4, &"𝄞".repeat(128), "Long name body."),
            turn("user", fake, 5),
        ]
    );
    assert!(!reply.more);
}

const PHONE_BODY: &str = "[Sent from the owner's phone (Pixel).]\nPlease check tests.";

fn from_peer(name: &str, body: &str) -> String {
    format!("[ASB Bridge peer message from {name}, sessionId p-1. Reply with send_message.]\n{body}")
}

#[test]
fn from_phone_follows_the_owner_proxy_identity_without_requiring_a_text_prefix() {
    let fixture = Fixture::new([
        user(1, from_peer("Phone", PHONE_BODY)),
        user(2, from_peer("user-2", PHONE_BODY)),
        user(3, from_peer("Phone", "Plain body without phone line.")),
        user(4, from_peer("Phonex", PHONE_BODY)),
    ]);
    let reply = fixture.read(&PLAIN);
    let from_phone: Vec<_> = reply.turns.iter().map(|turn| turn.get("fromPhone")).collect();
    let yes = Some(&Value::Bool(true));
    assert_eq!(from_phone, [yes, yes, yes, None]);
}

#[test]
fn internal_tags_and_non_chat_records_produce_no_turns_and_leak_no_secret_shaped_strings() {
    let secret = "sk-test-0000MADEUP";
    let fixture = Fixture::new([
        json!({ "type": "session_meta", "timestamp": iso(1), "payload": { "id": "s1", "note": secret } }),
        user(2, "<codex_internal_context>INTERNAL1</codex_internal_context>"),
        user(3, "<send_user_message_question_reply>INTERNAL2</send_user_message_question_reply>"),
        user(4, "<environment_context>INTERNAL3</environment_context>"),
        user(5, "<user_instructions>INTERNAL4</user_instructions>"),
        user(6, "<turn_aborted>INTERNAL5</turn_aborted>"),
        user(7, "Visible user prompt."),
        event(iso(8), json!({ "type": "tool_output", "text": format!("output with {secret}") })),
        event(iso(9), json!({ "type": "token_count", "info": { "total": 42 } })),
        event(
            iso(10),
            json!({ "type": "function_call", "name": "exec_command", "call_id": "c1", "arguments": secret }),
        ),
        event(iso(11), json!({ "type": "exec_command_end", "stdout": format!("done {secret}"), "exit_code": 0 })),
        event(iso(12), json!({ "type": "reasoning", "text": format!("thinking {secret}") })),
        agent(13, "Visible assistant reply."),
    ]);
    let reply = fixture.read(&PLAIN);
    assert_eq!(
        reply.turns,
        [turn("user", "Visible user prompt.", 7), turn("assistant", "Visible assistant reply.", 13)]
    );
    assert!(!reply.more);
    assert_hidden(&reply, &[secret, "INTERNAL", "tool_output", "exec_command"]);
}

#[test]
fn limit_bounds_more_flag_for_extra_turns_and_files_above_8_mib_and_cut_first_line_of_tail_read() {
    let fixture = Fixture::new((1..=35).map(|number| user(number, format!("Turn {number}"))));
    let one = fixture.read(&limit(1));
    assert_eq!((one.turns, one.more, one.older.is_some()), (vec![turn("user", "Turn 35", 35)], true, true));
    for count in [30, 0, 31] {
        let page = fixture.read(&limit(count));
        assert_eq!((field(&page, "text"), page.more), (numbered(6, 30).iter().map(String::as_str).collect(), true));
    }
    // Filler lines push the read window past byte 0, so the first line of the read is cut inside its JSON.
    let filler = std::iter::repeat_n(tool_output(1200), 7000);
    write(&fixture.file, filler.chain([user(2, "Tail prompt."), agent(3, "Tail reply.")]));
    assert!(fs::metadata(&fixture.file).unwrap().len() > 8 * 1024 * 1024);
    let tail = fixture.read(&PLAIN);
    let turns = vec![turn("user", "Tail prompt.", 2), turn("assistant", "Tail reply.", 3)];
    assert_eq!(tail, ChatPage { turns, more: true, older: None });
}

#[test]
fn the_256_kib_cap_keeps_30_turns_of_2000_4_byte_characters_and_drops_oldest_turns_when_json_exceeds_it() {
    let prompts = |character: &str| {
        let text = character.repeat(MESSAGE_TEXT_LIMIT);
        (1..=30).map(move |second| user(second, text.clone()))
    };
    // About 242 KiB of JSON.
    let fixture = Fixture::new(prompts("𝄞"));
    let whole = fixture.read(&PLAIN);
    assert!(bytes(&whole) <= MAX_CHAT_REPLY_BYTES);
    assert_eq!((whole.turns.len(), whole.more), (30, false));
    // 6 bytes for each character in JSON: about 360 KiB.
    write(&fixture.file, prompts("\u{1}"));
    let capped = fixture.read(&PLAIN);
    assert!(capped.more && (1..30).contains(&capped.turns.len()) && bytes(&capped) <= MAX_CHAT_REPLY_BYTES);
    assert_eq!(*capped.turns.last().unwrap(), turn("user", &"\u{1}".repeat(MESSAGE_TEXT_LIMIT), 30));
}

#[test]
fn a_corrupt_zst_path_and_a_missing_file_are_errors() {
    let fixture = empty();
    fs::write(fixture.zst(), "not-even-read").unwrap();
    assert!(matches!(read_codex_chat(&fixture.zst(), &PLAIN), Err(ChatError::Other { .. })));
    let missing = format!("{}.missing", fixture.file);
    assert!(matches!(read_codex_chat(&missing, &PLAIN), Err(ChatError::Missing(_))));
}

#[test]
fn a_long_prompt_is_cut_to_2000_code_points() {
    let fixture = Fixture::new([
        user(1, format!("{} overflow", "𝄞".repeat(MESSAGE_TEXT_LIMIT - 1))),
        agent(2, "Short reply."),
        user(3, from_peer("Phone", "[Sent from the owner's phone (Phone).]\nHi")),
    ]);
    let reply = fixture.read(&PLAIN);
    let text = field(&reply, "text")[0];
    assert_eq!(
        (&reply.turns[0]["cut"], text.chars().count(), text.ends_with('…')),
        (&json!(true), MESSAGE_TEXT_LIMIT, true)
    );
}

#[test]
fn an_empty_or_whitespace_only_user_message_makes_no_turn() {
    let fixture = Fixture::new([user(1, "Real prompt."), user(2, ""), user(3, "   \n\t "), agent(4, "Real reply.")]);
    assert_eq!(fixture.read(&PLAIN).turns, [turn("user", "Real prompt.", 1), turn("assistant", "Real reply.", 4)]);
}

/// The two tests of a phone message with a file: the old record shape and the new one.
#[test]
fn a_phone_turn_with_attached_files_hides_the_pc_path_and_tools_gives_attachments() {
    let path = "/tmp/made-up/phone-files/0123456789abcdef0123456789abcdef/shot.png";
    let body = format!(
        "[Sent from the owner's phone (Pixel) through ASB.]\nAttached file: {path} (shot.png, 2 KB)\nLook at this."
    );
    let message = from_peer("Phone", &body);
    for record in [user(1, message.clone()), user_item(1, &message)] {
        let fixture = Fixture::new([record]);
        let plain = fixture.read(&PLAIN);
        assert_hidden(&plain, &["/tmp/made-up", "attachments"]);
        assert!(field(&plain, "text")[0].contains("Attached file: shot.png"));
        assert_eq!(plain.turns[0]["fromPhone"], true);
        let with_tools = fixture.read(&TOOLS);
        assert_hidden(&with_tools, &["/tmp/made-up"]);
        assert_eq!(with_tools.turns[0]["attachments"], json!([{ "name": "shot.png", "size": 2048 }]));
    }
}

#[test]
fn item_completed_user_joined_assistant_and_peer_turns_in_order_with_at_ms() {
    let mut phone = user_item(4, &from_peer("Phone", "[Sent from the owner's phone (Pixel).]\nFrom the phone."));
    phone["payload"]["item"]["client_id"] = "c-1".into();
    let mut bad_time = agent_item(5, "Bad time reply.", "commentary");
    bad_time["timestamp"] = "not-a-timestamp".into();
    let fixture = Fixture::new([
        user_item(1, "New shape prompt."),
        agent_item(2, "Commentary part.", "commentary"),
        agent_item(3, "Final part.", "final_answer"),
        phone,
        bad_time,
    ]);
    let text = "[Sent from the owner's phone (Pixel).]\nFrom the phone.";
    let wanted = json!({ "turns": [
        turn("user", "New shape prompt.", 1),
        turn("assistant", "Commentary part.\n\nFinal part.", 2),
        { "role": "peer", "name": "Phone", "text": text, "atMs": ms(4), "fromPhone": true, "cut": false },
        { "role": "assistant", "text": "Bad time reply.", "atMs": 0, "cut": false },
    ], "more": false });
    assert_eq!(js::stringify(&fixture.read(&PLAIN).to_value()), js::stringify(&wanted));
}

#[test]
fn item_completed_only_local_image_reasoning_and_command_execution_items_give_no_turn_and_unknown_parts_are_skipped() {
    let fixture = Fixture::new([
        item(
            1,
            json!({ "type": "UserMessage", "id": "a", "content": [{ "type": "local_image", "path": "/tmp/made-up/shot.png" }] }),
        ),
        item(2, json!({ "type": "Reasoning", "id": "b", "content": [{ "type": "text", "text": "thinking" }] })),
        item(3, json!({ "type": "CommandExecution", "id": "c", "command": "ls" })),
        item(
            4,
            json!({ "type": "AgentMessage", "id": "d", "content": [{ "type": "Image", "text": "not a text part" }] }),
        ),
        item(5, json!({ "type": "SubAgentActivity", "id": "e" })),
        event(iso(6), json!({ "type": "item_completed" })),
        event(iso(7), json!({ "type": "item_completed", "item": "not-an-object" })),
        user_item(8, "Kept prompt."),
    ]);
    assert_eq!(fixture.read(&PLAIN).turns, [turn("user", "Kept prompt.", 8)]);
}

/// The records of both shapes, where one shape repeats the record of the other one just before it.
fn duplicates() -> [Value; 5] {
    [
        user(1, "Same prompt."),
        user_item(2, "Same prompt."),
        agent(3, "Same reply."),
        agent_item(4, "Same reply.", "commentary"),
        agent_item(5, "After the duplicate.", "final_answer"),
    ]
}

fn without_duplicates() -> [Value; 2] {
    [turn("user", "Same prompt.", 1), turn("assistant", "Same reply.\n\nAfter the duplicate.", 3)]
}

#[test]
fn a_file_with_both_shapes_reads_both_in_order_and_drops_only_a_cross_shape_duplicate_of_the_record_just_before() {
    let new_reply = agent_item(4, "New reply.", "final_answer");
    let fixture =
        Fixture::new([user(1, "Old prompt."), agent(2, "Old reply."), user_item(3, "New prompt."), new_reply]);
    assert_eq!(
        fixture.read(&PLAIN).turns,
        [
            turn("user", "Old prompt.", 1),
            turn("assistant", "Old reply.", 2),
            turn("user", "New prompt.", 3),
            turn("assistant", "New reply.", 4),
        ]
    );
    write(&fixture.file, duplicates());
    assert_eq!(fixture.read(&PLAIN).turns, without_duplicates());
}

#[test]
fn two_equal_user_prompts_of_the_same_shape_in_a_row_are_both_kept() {
    let fixture =
        Fixture::new([user_item(1, "continue"), user_item(2, "continue"), user(3, "again"), user(4, "again")]);
    assert_eq!(field(&fixture.read(&PLAIN), "text"), ["continue", "continue", "again", "again"]);
}

// Codex 0.169+ compresses a log after 7 days with no use to `<rollout_path>.zst`, deletes the plain file, and keeps the plain path in its database.

#[test]
fn a_zst_next_to_a_missing_plain_path_gives_the_same_turns_as_the_plain_file_of_the_same_text() {
    let records = || {
        let reply = agent_item(4, "New shape reply.", "final_answer");
        [user(1, "Compressed prompt."), agent(2, "Compressed reply."), user_item(3, "New shape prompt."), reply]
    };
    let (plain, fixture) = (Fixture::new(records()).read(&PLAIN), Fixture::packed(records()));
    assert_eq!(
        field(&plain, "text"),
        ["Compressed prompt.", "Compressed reply.", "New shape prompt.", "New shape reply."]
    );
    assert_eq!(fixture.read(&PLAIN), plain);
    // A path that already ends in `.zst` reads that file.
    assert_eq!(valid(read_codex_chat(&fixture.zst(), &PLAIN).unwrap()), plain);
    // The plain log wins when both exist.
    write(&fixture.file, [user(9, "Plain wins.")]);
    assert_eq!(field(&fixture.read(&PLAIN), "text"), ["Plain wins."]);
}

#[test]
fn a_zst_with_both_record_shapes_and_the_cross_shape_duplicate_drop_parses_as_the_plain_read() {
    let hidden = user(6, "<environment_context>HIDDEN</environment_context>");
    let reply = Fixture::packed(duplicates().into_iter().chain([hidden])).read(&PLAIN);
    assert_eq!((reply.turns, reply.more), (without_duplicates().into(), false));
}

#[test]
fn a_zst_with_more_than_200_turns_keeps_the_newest_ones_and_more_is_true() {
    let fixture = Fixture::packed((1..=260).map(|number| user(number % 60, format!("Turn {number}"))));
    let one = fixture.read(&limit(1));
    assert_eq!((field(&one, "text"), one.more), (vec!["Turn 260"], true));
    let thirty = fixture.read(&PLAIN);
    assert_eq!((field(&thirty, "text"), thirty.more), (numbered(231, 30).iter().map(String::as_str).collect(), true));
}

#[test]
fn a_zst_line_over_the_4_mib_cap_is_skipped_and_the_rest_is_read() {
    let giant = user(2, "X".repeat(4 * 1024 * 1024 + 1));
    let fixture = Fixture::packed([user(1, "Before the giant line."), giant, user(3, "After the giant line.")]);
    let reply = fixture.read(&PLAIN);
    assert_eq!((field(&reply, "text"), reply.more), (vec!["Before the giant line.", "After the giant line."], false));
}

/// The counters of the reader belong to the whole process, so each test that reads them has its own one.
#[cfg(unix)]
mod counters {
    use std::io::Write;
    use std::sync::Barrier;

    use asb_core::chat::codex::codex_chat_stats;

    use super::*;
    use crate::support::in_own_process;

    fn error(fixture: &Fixture) -> String {
        let ChatError::Other { message, .. } = read_codex_chat(&fixture.file, &PLAIN).unwrap_err() else { panic!() };
        message
    }

    /// The first frame header of a made-up log that claims `bytes` in one segment (so without a window descriptor), with a content size of 1, 2, 4, or 8
    /// bytes and no body.
    fn frame_header(bytes: u64, size_flag: u8) -> Vec<u8> {
        let mut header = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20 | (size_flag << 6)];
        let size = if size_flag == 1 { bytes - 256 } else { bytes };
        header.extend(&size.to_le_bytes()[..1 << size_flag]);
        header
    }

    #[test]
    fn two_parallel_calls_for_one_zst_path_share_one_decompression() {
        if in_own_process(
            "part_chat::codex_chat::counters::two_parallel_calls_for_one_zst_path_share_one_decompression",
            &[],
        )
        .is_none()
        {
            return;
        }
        // The line in the middle makes the read long enough for the second call.
        let fixture = Fixture::packed([user(1, "Turn 1"), tool_output(400 * 1024 * 1024), user(2, "Turn 2")]);
        let start = Barrier::new(2);
        let read = || {
            start.wait();
            fixture.read(&PLAIN)
        };
        let (first, second) = std::thread::scope(|scope| {
            let other = scope.spawn(read);
            (read(), other.join().unwrap())
        });
        assert_eq!((field(&first, "text"), &second), (vec!["Turn 1", "Turn 2"], &first));
        let stats = codex_chat_stats();
        assert!(stats.decompressions == 1 && stats.decompressed_bytes > 0);
        // A later call is a new read, not the old result.
        fixture.read(&PLAIN);
        assert_eq!(codex_chat_stats().decompressions, 2);
    }

    /// The tests of a header without a size, with a size over 512 MiB, and with the sizes of 1, 2, and 4 bytes.
    #[test]
    fn the_frame_header_decides_before_any_decompression() {
        if in_own_process("part_chat::codex_chat::counters::the_frame_header_decides_before_any_decompression", &[])
            .is_none()
        {
            return;
        }
        let fixture = empty();
        // Streaming compression writes no content size in its header.
        let lines = jsonl(std::iter::repeat_n(user(1, "Turn."), 50));
        let mut encoder = zstd::Encoder::new(Vec::new(), 3).unwrap();
        encoder.write_all(lines.as_bytes()).unwrap();
        encoder.flush().unwrap();
        fs::write(fixture.zst(), encoder.finish().unwrap()).unwrap();
        assert!(error(&fixture).contains("No content size"));
        fs::write(fixture.zst(), frame_header(600 * 1024 * 1024, 3)).unwrap();
        assert!(error(&fixture).contains("too large"));
        assert_eq!((codex_chat_stats().decompressions, codex_chat_stats().decompressed_bytes), (0, 0));
        // A header under the cap with no body: the reader takes the size and runs the stream, which fails at the end of the file.
        for (count, (flag, bytes)) in (1..).zip([(0, 100), (1, 300), (2, 70_000)]) {
            fs::write(fixture.zst(), frame_header(bytes, flag)).unwrap();
            assert_eq!(error(&fixture), "unexpected end of file");
            assert_eq!(codex_chat_stats().decompressions, count, "content size flag {flag}");
        }
    }

    #[test]
    fn the_etag_of_a_compressed_log_gives_no_read_for_the_same_file_and_a_page_for_a_change_or_another_query() {
        const NAME: &str = "part_chat::codex_chat::counters::the_etag_of_a_compressed_log_gives_no_read_for_the_same_file_and_a_page_for_a_change_or_another_query";
        if in_own_process(NAME, &[]).is_none() {
            return;
        }
        let fixture = Fixture::packed([user(1, "A prompt."), agent(2, "A reply.")]);
        let read = |options: &ChatOptions, if_none_match: &str| match read_codex_chat_reply(
            &fixture.file,
            options,
            if_none_match,
        )
        .unwrap()
        {
            ChatReply::Page { etag, page } => (etag.unwrap(), Some(valid(page))),
            ChatReply::NotModified { etag } => (etag, None),
        };
        let is_tag = |etag: &str, end: &str| {
            let hash = etag.strip_prefix("W/\"").and_then(|etag| etag.strip_suffix(end)).unwrap();
            hash.len() == 22 && hash.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        };
        let (first, page) = read(&PLAIN, "");
        assert!(is_tag(&first, "-30-0\""));
        assert_hidden(page.as_ref().unwrap(), &[&fixture.file]);
        assert_eq!(field(&page.unwrap(), "text"), ["A prompt.", "A reply."]);
        assert_eq!((read(&PLAIN, &first), codex_chat_stats().decompressions), ((first.clone(), None), 1));

        fixture.pack(&jsonl([user(1, "A prompt."), agent(2, "A reply."), user(3, "A third prompt.")]));
        let (changed, page) = read(&PLAIN, &first);
        assert_ne!(changed, first);
        assert_eq!(field(&page.unwrap(), "text"), ["A prompt.", "A reply.", "A third prompt."]);
        let (limited, page) = read(&limit(1), &changed);
        assert!(is_tag(&limited, "-1-0\""));
        assert_eq!(field(&page.unwrap(), "text"), ["A third prompt."]);
        let (with_tools, page) = read(&TOOLS, &changed);
        assert!(is_tag(&with_tools, "-30-1\"") && page.is_some());
    }
}

#[test]
fn a_bridge_send_message_to_the_phone_row_shows_as_an_assistant_turn_with_its_text_and_no_other_mcp_call_does() {
    // The session ID of the phone row comes from its own peer header in this session.
    let phone = "11111111-2222-4333-8444-555555555555";
    let body = "[Sent from the owner's phone (Pixel) through ASB.]\nMade-up phone text.";
    let output = format!("[ASB Bridge peer message from Phone-2, sessionId {phone}. Reply with send_message.]\n{body}");
    let call = |second, server: &str, tool: &str, arguments: Value| {
        item(
            second,
            json!({ "type": "McpToolCall", "id": "m-1", "server": server, "tool": tool, "arguments": arguments }),
        )
    };
    let send = |second, arguments| call(second, "asb_bridge", "send_message", arguments);
    let fixture = Fixture::new([
        item(
            1,
            json!({ "type": "FunctionCallOutput", "namespace": "asb_bridge", "name": "peer_message", "output": output }),
        ),
        agent_item(2, "Done.", "final_answer"),
        send(3, json!({ "sessionId": phone, "text": "The reply to the phone." })),
        // Another tool on the same server, another server, a peer that is not a phone, and no text: no turn.
        call(4, "asb_bridge", "list_sessions", json!({})),
        call(5, "other", "send_message", json!({ "sessionId": phone, "text": "Other server." })),
        send(6, json!({ "sessionId": phone.replacen("11111111", "99999999", 1), "text": "Not a phone." })),
        send(7, json!({ "sessionId": phone })),
        // The Claude `to` shape is not an ASB Bridge target.
        send(8, json!({ "to": "Phone-2", "text": "By name." })),
    ]);
    let wanted = [&*format!("peer: {body}"), "assistant: Done.", "assistant: The reply to the phone."];
    assert_eq!(roles(&fixture.read(&PLAIN)), wanted);
}

#[test]
fn a_bridge_delivery_logged_as_the_peer_message_tool_output_is_a_peer_turn_and_other_tool_outputs_are_not() {
    let output = |second, name: &str, namespace: &str, text: &str| {
        item(
            second,
            json!({ "type": "FunctionCallOutput", "id": "o-1", "name": name, "namespace": namespace, "output": text }),
        )
    };
    let frame = from_peer("Phone", "[Sent from the owner's phone (Pixel) through ASB.]\nMade-up check.")
        .replace("message from", "message 0a from");
    let fixture = Fixture::new([
        user_item(1, "Start."),
        agent_item(2, "Ready.", "final_answer"),
        output(3, "peer_message", "asb_bridge", &frame),
        output(4, "exec", "shell", &frame),
        output(5, "peer_message", "asb_bridge", "no header"),
        agent_item(6, "Received.", "final_answer"),
    ]);
    let reply = fixture.read(&PLAIN);
    assert_eq!(field(&reply, "role"), ["user", "assistant", "peer", "assistant"]);
    let peer = &reply.turns[2];
    assert_eq!((&peer["name"], &peer["atMs"], &peer["fromPhone"]), (&json!("Phone"), &json!(ms(3)), &json!(true)));
}

#[test]
fn codex_pages_across_the_plain_tail_boundary_and_pages_a_small_packed_rollout() {
    let turns = |first: usize, last: usize| (first..=last).map(|number| user(1, format!("Turn {number}")));
    let filler = || std::iter::repeat_n(tool_output(1024 * 1024), 9);
    let fixture = Fixture::new(turns(1, 45).chain(filler()).chain(turns(46, 75)));
    let check = |file: &str| {
        let read = |options: &ChatOptions| valid(read_codex_chat(file, options).unwrap());
        let first = read(&PLAIN);
        assert_eq!(field(&first, "text"), numbered(46, 30));
        let second = read(&before(&first));
        assert_eq!(field(&second, "text"), numbered(16, 30));
        let third = read(&before(&second));
        assert_eq!(
            (field(&third, "text"), &third.older),
            (numbered(1, 15).iter().map(String::as_str).collect(), &None)
        );
    };
    check(&fixture.file);
    fixture.pack(&jsonl(turns(1, 75)));
    check(&fixture.zst());
    let first = fixture.read(&PLAIN);
    assert_eq!(read_codex_chat(&fixture.zst(), &before(&first)), Err(ChatError::InvalidCursor));
    // A compressed log above 8 MiB has no older pages.
    fixture.pack(&jsonl(filler().chain(turns(1, 75))));
    let large = valid(read_codex_chat(&fixture.zst(), &PLAIN).unwrap());
    assert_eq!((field(&large, "text"), &large.older), (numbered(46, 30).iter().map(String::as_str).collect(), &None));
}

#[test]
fn codex_cursors_survive_appends_but_reject_bad_replaced_or_truncated_rollouts() {
    let turns = |first: usize, last: usize| jsonl((first..=last).map(|number| user(1, format!("Turn {number}"))));
    let fixture = empty();
    fs::write(&fixture.file, turns(1, 75)).unwrap();
    let ChatReply::Page { etag: Some(etag), page: first } = read_codex_chat_reply(&fixture.file, &PLAIN, "").unwrap()
    else {
        panic!()
    };
    append(&fixture.file, &turns(76, 80));
    let ChatReply::Page { etag: Some(newest), page } = read_codex_chat_reply(&fixture.file, &PLAIN, &etag).unwrap()
    else {
        panic!()
    };
    assert_ne!(newest, etag);
    assert_eq!(field(&page, "text"), numbered(51, 30));
    // An older page has no tag, also when the request has one.
    let ChatReply::Page { etag: None, page } = read_codex_chat_reply(&fixture.file, &before(&first), &etag).unwrap()
    else {
        panic!()
    };
    assert_eq!(field(&page, "text"), numbered(16, 30));

    let refused = |cursor: &str| {
        let options = ChatOptions { before: Some(cursor), ..PLAIN };
        assert_eq!(read_codex_chat(&fixture.file, &options), Err(ChatError::InvalidCursor), "{cursor:?}");
    };
    ["bad", "\n"].into_iter().for_each(refused);
    let older = first.older.as_deref().unwrap();
    fs::OpenOptions::new().write(true).open(&fixture.file).unwrap().set_len(turns(1, 74).len() as u64).unwrap();
    refused(older);
    let new_file = format!("{}.new", fixture.file);
    fs::write(&new_file, turns(1, 75)).unwrap();
    fs::rename(new_file, &fixture.file).unwrap();
    refused(older);
}

/// No baseline test: Node.js waits with no end for a writer of the pipe.
#[cfg(target_os = "linux")]
#[test]
fn a_pipe_and_a_file_with_no_end_give_no_turns_and_no_wait() {
    let fixture = empty();
    for pipe in [&fixture.file, &fixture.zst()] {
        rustix::fs::mkfifoat(rustix::fs::CWD, pipe, rustix::fs::Mode::RWXU).unwrap();
        assert!(matches!(read_codex_chat(pipe, &PLAIN), Err(ChatError::Other { .. })));
    }
    assert_eq!(read_codex_chat("/dev/zero", &PLAIN).unwrap().turns, [] as [Value; 0]);
}

/// No baseline test: only the end of a file of 5 GiB is read.
#[cfg(target_os = "linux")]
#[test]
fn a_very_large_log_shows_its_newest_turns() {
    let fixture = empty();
    fs::File::create(&fixture.file).unwrap().set_len(5 << 30).unwrap();
    append(&fixture.file, &format!("\n{}", jsonl([user(1, "The newest.")])));
    let page = fixture.read(&PLAIN);
    assert_eq!((roles(&page), page.more, page.older), (vec!["user: The newest.".to_owned()], true, None));
}
