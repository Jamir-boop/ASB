//! `test/opencode-chat.test.mjs`: the reader. The routes, the messages, the binder, the member path, and the relay rules are in later parts.

use asb_core::limits::MESSAGE_TEXT_LIMIT;
use std::cell::Cell;
use std::fs;
use std::time::{Duration, Instant};

use asb_core::chat::ChatError;
use asb_core::chat::opencode::{ReadLimits, open_code_deliver_outcome, read_open_code_chat, read_with_limits};
use asb_core::chat::page::{ChatOptions, ChatPage};
use asb_core::js;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::{PLAIN, before, field, limit, ms, numbered, roles, valid};
use crate::support::at;

const SESSION: &str = "ses_abcdef";

struct Store {
    _folder: tempfile::TempDir,
    file: String,
    database: Connection,
}

/// The time of a message, in milliseconds after the made-up minute.
fn later(at: i64) -> i64 {
    ms(0) + at
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

impl Store {
    /// A made-up OpenCode database: `session_message` and `session_part`. The message `data` uses the `content` part shape that OpenCode 2 writes, and a part
    /// row the `{ type, text }` shape of the parts table.
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let file = at(&folder, "opencode.db");
        let database = Connection::open(&file).unwrap();
        database
            .execute_batch(
                "create table session_message (id text, session_id text, type text, seq integer, time_created integer, time_updated integer, data text);
                create table session_part (session_id text, message_id text, type text, time_created integer, data text);",
            )
            .unwrap();
        Self { file, database, _folder: folder }
    }

    /// `data` is the own keys of the message; an array is its `content`.
    fn message(&self, id: &str, kind: &str, at: i64, data: Value) -> &Self {
        self.numbered_message(id, kind, at, data, 1)
    }

    fn numbered_message(&self, id: &str, kind: &str, at: i64, data: Value, seq: i64) -> &Self {
        let data = if data.is_array() { json!({ "content": data }) } else { data };
        let mut statement = self.database.prepare("insert into session_message values (?, ?, ?, ?, ?, ?, ?)").unwrap();
        statement.execute(params![id, SESSION, kind, seq, later(at), later(at), js::stringify(&data)]).unwrap();
        self
    }

    fn part(&self, id: &str, at: i64, kind: &str, data: Value) -> &Self {
        let mut statement = self.database.prepare("insert into session_part values (?, ?, ?, ?, ?)").unwrap();
        statement.execute(params![SESSION, id, kind, later(at), js::stringify(&data)]).unwrap();
        self
    }

    /// The real parts of one assistant message: reasoning, text, and a tool.
    fn assistant(&self, id: &str, at: i64, reply: &str) -> &Self {
        self.message(id, "assistant", at, json!([])).assistant_parts(id, at, reply)
    }

    fn assistant_parts(&self, id: &str, at: i64, reply: &str) -> &Self {
        self.part(id, at, "reasoning", json!({ "type": "reasoning", "text": "thinking" }));
        self.part(id, at, "text", text(reply)).part(id, at + 1, "tool", json!({ "type": "tool", "name": "shell" }))
    }

    fn read(&self, options: &ChatOptions) -> ChatPage {
        valid(read_open_code_chat(&self.file, SESSION, options).unwrap())
    }

    /// The page, and the count of the message rows that the read looked at.
    fn read_counted(&self) -> (ChatPage, usize) {
        let count = Cell::new(0);
        let limits = ReadLimits { messages_read: Some(&count), ..ReadLimits::default() };
        let page = valid(read_with_limits(&self.file, SESSION, &PLAIN, &limits).unwrap());
        (page, count.get())
    }
}

fn error(file: &str) -> String {
    match read_open_code_chat(file, SESSION, &PLAIN) {
        Err(ChatError::Other { message, .. }) => message,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_reader_gives_the_p1_reply_from_content_parts_oldest_first_with_the_claude_text_cut() {
    let store = Store::new();
    store
        .message("m1", "user", 1000, json!([text("First prompt.")]))
        .message("m2", "assistant", 2000, json!([text("First reply.")]))
        // A tool part makes no turn; a text part after it joins the same assistant turn.
        .message("m3", "assistant", 2500, json!([{ "type": "tool", "name": "shell" }, text("Second reply.")]))
        .message("m4", "user", 3000, json!([text(&"é".repeat(2005))]))
        .message("m5", "synthetic", 3500, json!([text("A synthetic frame is not a chat turn.")]));
    let reply = store.read(&PLAIN);
    assert_eq!((reply.more, reply.turns.len(), &reply.older), (false, 4, &None));
    assert_eq!(roles(&reply)[..3], ["user: First prompt.", "assistant: First reply.", "assistant: Second reply."]);
    let long = &reply.turns[3];
    assert_eq!((&long["role"], &long["cut"]), (&json!("user"), &json!(true)));
    assert_eq!(long["text"], format!("{}…", "é".repeat(MESSAGE_TEXT_LIMIT - 1)));
    let limited = store.read(&limit(2));
    assert_eq!((field(&limited, "role"), limited.more), (vec!["assistant", "user"], true));
}

#[test]
fn the_reader_gives_the_same_turns_from_session_part_text_rows_in_time_order() {
    let store = Store::new();
    store
        .message("m1", "user", 1000, json!([]))
        .message("m2", "assistant", 2000, json!([]))
        .part("m1", 1000, "text", text("From a part."))
        .part("m2", 2000, "text", text("The part reply."))
        .part("m2", 2100, "text", text("More of the reply."));
    assert_eq!(roles(&store.read(&PLAIN)), ["user: From a part.", "assistant: The part reply.\n\nMore of the reply."]);
}

/// Also the second test of the lock: it has the same call as the route.
#[test]
fn a_missing_table_or_column_a_lock_and_the_folders_of_rune_are_errors() {
    let folder = tempfile::tempdir().unwrap();
    let file = at(&folder, "opencode.db");
    let database = Connection::open(&file).unwrap();
    database.execute_batch("create table session_v2 (id text)").unwrap();
    assert_eq!(error(&file), "No OpenCode message table.");
    database
        .execute_batch("create table session_message (id text, session_id text, type text, time_created integer)")
        .unwrap();
    assert_eq!(error(&file), "OpenCode schema mismatch.");

    // The busy timeout ends the read of a locked database with an error, not a wait loop.
    let store = Store::new();
    store.message("m1", "user", 1000, json!({ "text": "Held." }));
    store.database.execute_batch("begin exclusive").unwrap();
    let started = Instant::now();
    assert!(error(&store.file).contains("locked"));
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    store.database.execute_batch("rollback").unwrap();
    assert_eq!(roles(&store.read(&PLAIN)), ["user: Held."]);

    // The folders of Rune and of the official app are never opened, also with a readable database.
    for name in ["rune-opencode", "rune-opencode.stable", "Rune-OpenCode.beta"] {
        let folder = at(&folder, name);
        fs::create_dir(&folder).unwrap();
        let file = at(&folder, "opencode.db");
        fs::copy(&store.file, &file).unwrap();
        assert_eq!(error(&file), "No OpenCode chat database.");
    }
    assert!(matches!(read_open_code_chat(&at(&folder, "missing.db"), SESSION, &PLAIN), Err(ChatError::Missing(_))));
}

/// One damaged bit in the schema makes `Id` of `id`. The statement still finds the column, but the result has the name of the schema.
#[test]
fn a_chat_with_a_damaged_name_of_the_id_column_shows_its_messages() {
    let store = Store::new();
    store.message("m1", "user", 1000, json!({ "text": "First." }));
    store.message("m2", "assistant", 2000, json!([text("Second.")]));
    store.database.execute_batch("alter table session_message rename column id to \"Id\"").unwrap();
    // 1.26.0 cannot ask for the parts then.
    assert_eq!(error(&store.file), "Provided value cannot be bound to SQLite parameter 2.");
    store.database.execute_batch("drop table session_part").unwrap();
    assert_eq!(roles(&store.read(&PLAIN)), ["user: First.", "assistant: Second."]);
}

/// A database that a person changed: columns with no type keep each value as it is.
#[test]
fn a_message_with_an_infinite_id_or_none_shows_only_its_own_parts() {
    let store = Store::new();
    let tables = "drop table session_message; drop table session_part;
        create table session_message (id, session_id, type, seq, time_created, data);
        create table session_part (session_id, message_id, type, time_created, data);";
    store.database.execute_batch(tables).unwrap();
    for (at, id) in ["9e999", "-9e999", "null", "5", "'5'"].into_iter().enumerate() {
        let part = js::stringify(&text(&format!("Part of {id}.")));
        let sql = format!(
            "insert into session_message values ({id}, '{SESSION}', 'assistant', {at}, {at}, '{{}}');
            insert into session_part values ('{SESSION}', {id}, 'text', {at}, ?);"
        );
        let (message, part_row) = sql.split_once(";\n").unwrap();
        store.database.execute(message, []).unwrap();
        store.database.execute(part_row, [part]).unwrap();
    }
    // No part has the ID null for SQL.
    let wanted = ["9e999", "-9e999", "5", "'5'"].map(|id| format!("assistant: Part of {id}."));
    assert_eq!(roles(&store.read(&PLAIN)), wanted);
}

#[test]
fn the_deliver_result_of_a_send_is_unknown_never_submitted_and_a_not_sent_result_is_kept() {
    for outcome in [json!({ "outcome": "submitted" }), json!({ "outcome": "unknown" }), Value::Null] {
        assert_eq!(open_code_deliver_outcome(outcome), json!({ "outcome": "unknown" }));
    }
    let refused = json!({ "outcome": "not-sent", "reason": "rate-limited" });
    assert_eq!(open_code_deliver_outcome(refused.clone()), refused);
}

fn peer_frame(input_id: &str, from: &str, session: &str, body: &str) -> Value {
    json!({ "text": format!("[ASB Bridge peer message {input_id} from {from}sessionId {session}. Reply with send_message.]\n{body}") })
}

#[test]
fn a_real_shape_database_gives_user_and_assistant_turns_that_alternate_in_time_order() {
    let store = Store::new();
    // A user message has no part: its text is `data.text`. An assistant message has parts only, with `content: []`.
    store.message("u1", "user", 1000, json!({ "text": "First prompt.", "files": [], "agents": [] }));
    store.assistant("a1", 2000, "First reply.");
    store.message("u2", "user", 3000, json!({ "text": "Second prompt." })).assistant("a2", 4000, "Second reply.");
    let reply = store.read(&PLAIN);
    assert_eq!(
        roles(&reply),
        ["user: First prompt.", "assistant: First reply.", "user: Second prompt.", "assistant: Second reply."]
    );
    assert!(!reply.more);
}

#[test]
fn a_user_with_no_text_key_and_an_assistant_with_no_text_parts_fall_back_to_content() {
    let store = Store::new();
    let content = [text("From the content."), text("Second line.")];
    store.message("u1", "user", 1000, json!({ "content": content, "files": [] }));
    store.message("a1", "assistant", 2000, json!([text("Reply one."), text("Reply two.")]));
    assert_eq!(
        roles(&store.read(&PLAIN)),
        ["user: From the content.\nSecond line.", "assistant: Reply one.\n\nReply two."]
    );
}

#[test]
fn a_bridge_peer_synthetic_gives_a_peer_turn_with_only_its_name_and_body_and_a_phone_name_sets_from_phone() {
    let phone_body = "[Sent from the owner's phone (phone) through ASB.]\nHello from the phone.";
    let store = Store::new();
    store
        .message("u1", "user", 1000, json!({ "text": "Owner prompt." }))
        .message("s1", "synthetic", 1500, peer_frame("in_01", "laptop, ", "ses_peer1", "A peer message."))
        .message("s2", "synthetic", 2500, peer_frame("in_02", "user, ", "ses_peer2", phone_body))
        .message("s3", "synthetic", 3500, peer_frame("in_03", "", "ses_peer3", "Nameless body."));
    let turn = |role: &str, text: &str, at| json!({ "role": role, "text": text, "atMs": later(at), "cut": false });
    let peer = |name: &str, text: &str, at| json!({ "role": "peer", "name": name, "text": text, "atMs": later(at), "cut": false });
    let mut from_phone = peer("user", phone_body, 2500);
    from_phone["fromPhone"] = true.into();
    let wanted = [
        turn("user", "Owner prompt.", 1000),
        peer("laptop", "A peer message.", 1500),
        from_phone,
        peer("Peer", "Nameless body.", 3500),
    ];
    assert_eq!(store.read(&PLAIN).turns, wanted);
}

/// Also the test that a phone reply counts toward the limit.
#[test]
fn a_bridge_send_message_tool_part_that_names_the_phone_row_is_an_assistant_turn_and_other_tool_parts_are_not() {
    let store = Store::new();
    let phone = "ses_phone_1";
    store.message("s1", "synthetic", 1000, peer_frame("in_01", "Phone, ", phone, "A phone text."));
    let tool = |at, name: &str, input: Value| {
        store.part("a1", at, "tool", json!({ "type": "tool", "name": name, "state": { "input": input } }));
    };
    store.assistant("a1", 2000, "The reply.");
    let send = "asb_bridge_send_message";
    tool(2100, send, json!({ "sessionId": phone, "text": "The phone reply." }));
    // A shell tool part, a send to another session, and a send with no text: no turn.
    tool(2200, "shell", json!({ "command": "ls" }));
    tool(2300, send, json!({ "sessionId": "ses_other", "text": "Not a phone." }));
    tool(2400, send, json!({ "sessionId": phone }));
    assert_eq!(
        roles(&store.read(&PLAIN)),
        ["peer: A phone text.", "assistant: The reply.", "assistant: The phone reply."]
    );
    let limited = store.read(&limit(2));
    assert_eq!(
        (roles(&limited), limited.more),
        (vec!["assistant: The reply.".into(), "assistant: The phone reply.".into()], true)
    );
}

#[test]
fn other_synthetic_and_system_kind_messages_give_no_turn_and_a_user_prompt_loses_its_reminder_blocks() {
    let store = Store::new();
    let message = |kind: &str, at, text: &str| {
        store.message(&format!("m{at}"), kind, at, json!({ "text": text }));
    };
    message("user", 1000, "A real prompt.");
    message("synthetic", 1100, "<shell>ls -la</shell>");
    message("synthetic", 1200, "<subagent>result</subagent>");
    message("synthetic", 1300, "<background-result>done</background-result>");
    message("synthetic", 1400, "[not a Bridge header] text");
    message("synthetic", 1500, "A plain synthetic text.");
    ["system", "idle", "compaction"].into_iter().for_each(|kind| message(kind, 1600, "Never a turn."));
    message("user", 2000, "<system-reminder>hidden</system-reminder>Only this shows.");
    message("user", 2100, "<system-reminder>only</system-reminder>");
    assert_eq!(roles(&store.read(&PLAIN)), ["user: A real prompt.", "user: Only this shows."]);
}

#[test]
fn reasoning_and_tool_parts_never_show_and_limit_and_more_still_work_over_the_mixed_turns() {
    let store = Store::new();
    store
        .message("u1", "user", 1000, json!({ "text": "Prompt one." }))
        .message("a1", "assistant", 2000, json!([]))
        .part("a1", 2000, "reasoning", json!({ "type": "reasoning", "text": "hidden chain" }))
        .part("a1", 2001, "tool", json!({ "type": "tool", "name": "shell" }))
        .message("u2", "user", 3000, json!({ "text": "Prompt two." }))
        .message("a2", "assistant", 4000, json!([]))
        .part("a2", 4000, "step", json!({ "type": "step" }))
        .part("a2", 4001, "patch", json!({ "type": "patch", "text": "hidden patch" }))
        .part("a2", 4002, "text", json!({ "text": "Visible reply." }));
    assert_eq!(roles(&store.read(&PLAIN)), ["user: Prompt one.", "user: Prompt two.", "assistant: Visible reply."]);
    let limited = store.read(&limit(2));
    assert_eq!((field(&limited, "role"), limited.more), (vec!["user", "assistant"], true));
}

#[test]
fn a_bounded_read_loads_only_pages_of_the_session_5000_messages_with_a_few_turns_give_the_turns_and_read_few_rows() {
    let store = Store::new();
    store.database.execute_batch("begin").unwrap();
    for index in 0..4990 {
        let id = format!("s{index}");
        if index % 2 == 0 {
            store.numbered_message(
                &id,
                "synthetic",
                index,
                json!({ "text": format!("<shell>{index}</shell>") }),
                index,
            );
        } else {
            store.numbered_message(&id, "assistant", index, json!([]), index);
            store.part(&id, index, "reasoning", json!({ "type": "reasoning", "text": "thinking" }));
        }
    }
    for turn in 0..40 {
        let (at, seq) = (5000 + turn * 2, 4990 + turn * 2);
        store.numbered_message(&format!("u{turn}"), "user", at, json!({ "text": format!("Question {turn}.") }), seq);
        let id = format!("r{turn}");
        store.numbered_message(&id, "assistant", at + 1, json!([]), seq + 1);
        store.assistant_parts(&id, at + 1, &format!("Answer {turn}."));
    }
    store.database.execute_batch("commit").unwrap();
    // One page of 200 holds all 80 recent messages, and the read does not go on to the 4,990 below.
    let (reply, count) = store.read_counted();
    let wanted: Vec<_> = (25..40).flat_map(|turn| [format!("Question {turn}."), format!("Answer {turn}.")]).collect();
    assert_eq!((field(&reply, "text"), count, reply.more), (wanted.iter().map(String::as_str).collect(), 200, true));
}

#[test]
fn a_bounded_read_of_5000_short_alternating_turns_gives_the_newest_30_and_more_and_reads_one_page() {
    let store = Store::new();
    store.database.execute_batch("begin").unwrap();
    for index in 0..5000 {
        let (kind, data) = match index % 2 {
            0 => ("user", json!({ "text": format!("Turn {index}.") })),
            _ => ("assistant", json!([text(&format!("Reply {index}."))])),
        };
        store.numbered_message(&format!("m{index}"), kind, index, data, index + 1);
    }
    store.database.execute_batch("commit").unwrap();
    let (reply, count) = store.read_counted();
    let turn = |role: &str, text: &str, at| json!({ "role": role, "text": text, "atMs": later(at), "cut": false });
    assert_eq!((reply.turns.len(), reply.more, count), (30, true, 200));
    assert_eq!(reply.turns[29], turn("assistant", "Reply 4999.", 4999));
    assert_eq!(reply.turns[0], turn("user", "Turn 4970.", 4970));
}

#[test]
fn the_bounded_read_never_loads_more_than_2000_messages_a_session_of_only_non_turns_is_capped_with_more() {
    let store = Store::new();
    store.database.execute_batch("begin").unwrap();
    for index in 0..2500 {
        store.numbered_message(
            &format!("s{index}"),
            "synthetic",
            index,
            json!({ "text": "<shell>ls</shell>" }),
            index + 1,
        );
    }
    store.database.execute_batch("commit").unwrap();
    let (reply, count) = store.read_counted();
    assert_eq!((reply.turns, count, reply.more), (Vec::new(), 2000, true));
}

#[test]
fn opencode_pages_across_keyset_batches_while_new_messages_arrive() {
    let store = Store::new();
    let add = |numbers: std::ops::RangeInclusive<i64>| {
        for number in numbers {
            let data = json!({ "text": format!("Turn {number}") });
            store.numbered_message(&format!("m{number}"), "user", 1, data, number);
        }
    };
    add(1..=75);
    let read = |options: &ChatOptions| {
        let limits = ReadLimits { page_size: 10, ..ReadLimits::default() };
        valid(read_with_limits(&store.file, SESSION, options, &limits).unwrap())
    };
    let first = read(&PLAIN);
    assert_eq!(field(&first, "text"), numbered(46, 30));
    add(76..=80);
    assert_eq!(field(&read(&PLAIN), "text"), numbered(51, 30));
    let second = read(&before(&first));
    assert_eq!(field(&second, "text"), numbered(16, 30));
    let third = read(&before(&second));
    assert_eq!((field(&third, "text"), &third.older), (numbered(1, 15).iter().map(String::as_str).collect(), &None));
    let other = read_open_code_chat(&store.file, "ses_abcdefabcdef", &before(&first));
    assert_eq!(other, Err(ChatError::InvalidCursor));
}

/// No baseline test: Node.js reads on one thread. A chat read during a scan of the board must not fail with `database is locked`.
#[test]
fn a_chat_read_during_another_read_of_the_same_database_finds_no_lock() {
    let store = Store::new();
    store.message("m1", "user", 1000, json!([text("A prompt.")]));
    store.database.execute_batch("pragma journal_mode = wal;").unwrap();
    // The last close deletes the WAL, so each read makes it again and takes the whole file for a moment.
    let Store { _folder, file, database } = store;
    drop(database);
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                for _ in 0..100 {
                    asb_core::sqlite::query_sqlite_json(&file, "select id from session_message;").unwrap();
                    assert_eq!(read_open_code_chat(&file, SESSION, &PLAIN).unwrap().turns.len(), 1);
                }
            });
        }
    });
}
