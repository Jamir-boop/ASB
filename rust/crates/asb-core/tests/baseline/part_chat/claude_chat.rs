//! `test/claude-chat.test.mjs`. The heap test ("after the reply no made-up marker of the transcript stays in the heap") is the check here that no reply
//! and no error of the reader has the marker, because the reader keeps nothing between two calls.

use std::fs;

use asb_core::chat::ChatError;
use asb_core::chat::claude::{claude_chat_file, read_claude_chat};
use asb_core::chat::page::{ChatOptions, ChatPage, valid_chat_reply};
use asb_core::claude::desktop::ClaudeReader;
use asb_core::js::{self, Lossless};
use asb_core::limits::{MAX_CHAT_REPLY_BYTES, MESSAGE_TEXT_LIMIT};
use serde_json::{Value, json};

use super::{PLAIN, TOOLS, append, assert_hidden, before, field, iso, jsonl, limit, ms, numbered, roles, valid, write};
use crate::support::at;

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new(records: impl IntoIterator<Item = Value>) -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        write(fixture.file(), records);
        fixture
    }

    fn file(&self) -> String {
        at(&self.0, "synthetic.jsonl")
    }

    fn read(&self, options: &ChatOptions) -> ChatPage {
        read_claude_chat(&self.file(), options).unwrap()
    }
}

fn with(mut value: Value, extra: Value) -> Value {
    value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    value
}

fn user(second: usize, content: impl Into<Value>) -> Value {
    json!({ "type": "user", "timestamp": iso(second), "message": { "content": content.into() } })
}

fn assistant(second: usize, id: &str, content: Value) -> Value {
    json!({ "type": "assistant", "timestamp": iso(second), "message": { "id": id, "content": content } })
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn tool(id: &str, name: &str, input: Value) -> Value {
    json!({ "type": "tool_use", "id": id, "name": name, "input": input })
}

fn result(id: &str) -> Value {
    json!({ "type": "tool_result", "tool_use_id": id, "content": "RESULTMARK" })
}

fn turn(role: &str, text: &str, second: usize) -> Value {
    json!({ "role": role, "text": text, "atMs": ms(second), "cut": false })
}

fn tools_of(page: &ChatPage) -> Vec<&Value> {
    page.turns.iter().filter(|turn| turn["role"] == "tool").collect()
}

fn states(fixture: &Fixture) -> Vec<String> {
    tools_of(&fixture.read(&TOOLS)).iter().map(|tool| tool["state"].as_str().unwrap().to_owned()).collect()
}

/// The bytes of the reply with the longest thread ID.
fn bytes(page: &ChatPage) -> usize {
    js::stringify(&page.reply(&"x".repeat(512))).len()
}

#[test]
fn the_reader_builds_the_contract_turns_from_one_transcript_and_drops_every_other_record_kind() {
    let fixture = Fixture::new([
        user(1, "One made-up prompt."),
        with(assistant(2, "side", json!([text("SIDECHATMARK")])), json!({ "isSidechain": true })),
        assistant(3, "m1", json!([{ "type": "thinking", "thinking": "THINKMARK" }, text("First part.")])),
        assistant(4, "m1", json!([text("Second part."), tool("t1", "Bash", json!({ "command": "echo TOOLMARK" }))])),
        with(user(5, json!([result("t1")])), json!({ "toolUseResult": { "stdout": "RESULTMARK" } })),
        user(6, "Two <system-reminder>REMINDERMARK</system-reminder> prompt."),
        user(7, "<system-reminder>ALONEMARK</system-reminder>"),
        user(
            8,
            json!([{ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "IMAGEMARK" } }]),
        ),
        with(user(9, "SUMMARYMARK"), json!({ "isCompactSummary": true })),
        user(10, "<command-name>/clear</command-name>\n<local-command-stdout>COMMANDMARK</local-command-stdout>"),
        json!({ "type": "attachment", "timestamp": iso(11), "attachment": { "type": "queued_command",
            "origin": { "kind": "peer", "name": "Phone", "body": "Busy peer body." } } }),
        with(
            user(12, "envelope"),
            json!({ "isMeta": true, "origin": { "kind": "peer", "name": "Desk", "body": "Idle peer body." } }),
        ),
        assistant(
            13,
            "m2",
            json!([
                text("Sending now."),
                tool("s1", "SendMessage", json!({ "to": "Phone-7a [c6e30c]", "message": "Phone send body." })),
                tool("s2", "SendMessage", json!({ "to": "asb-main", "message": "MAINMARK" }))
            ]),
        ),
    ]);
    let reply = fixture.read(&PLAIN);
    let wanted = json!({ "turns": [
        turn("user", "One made-up prompt.", 1),
        turn("assistant", "First part.\n\nSecond part.", 3),
        turn("user", "Two  prompt.", 6),
        { "role": "peer", "name": "Phone", "text": "Busy peer body.", "atMs": ms(11), "fromPhone": true, "cut": false },
        { "role": "peer", "name": "Desk", "text": "Idle peer body.", "atMs": ms(12), "cut": false },
        turn("assistant", "Sending now.", 13),
        turn("assistant", "Phone send body.", 13),
    ], "more": false });
    assert_eq!(js::stringify(&reply.to_value()), js::stringify(&wanted));
    assert_hidden(&reply, &["MARK", "Bash", "tool_use", "tool_result"]);
}

fn from_peer(second: usize, name: &str, body: &str) -> Value {
    json!({ "type": "user", "timestamp": iso(second), "message": { "content": "x" }, "origin": { "kind": "peer", "name": name, "body": body } })
}

/// `phone-messages.test.mjs` 569
#[test]
fn a_phone_message_turn_has_from_phone_and_no_other_peer_turn_has_it() {
    let line = "[Sent from the owner's phone (Pixel) through ASB.]\nHello.";
    let answer = "[Sent from the owner's phone (Pixel) through ASB. It answers your question: \"Go on?\"]\nGo on";
    let rows = [
        ("Phone", line, true),
        ("Phone-2", line, true),
        ("Phone", "A peer without the first line.", true),
        ("Desk", line, false),
        ("Phone-x", line, false),
        ("peer-user-12", line, false),
        ("user", line, true),
        ("user-2", answer, true),
    ];
    let queued = |(second, (name, body, _)): (usize, &(&str, &str, bool))| {
        json!({ "type": "attachment", "timestamp": iso(second), "attachment": { "type": "queued_command",
            "origin": { "kind": "peer", "name": name, "body": body } } })
    };
    let page = Fixture::new(rows.iter().enumerate().map(queued)).read(&PLAIN);
    let wanted: Vec<_> = rows.iter().map(|(name, _, is_phone)| (*name, *is_phone)).collect();
    let found: Vec<_> =
        page.turns.iter().map(|turn| (turn["name"].as_str().unwrap(), turn.get("fromPhone").is_some())).collect();
    assert_eq!(found, wanted);
}

/// `phone-files.test.mjs` 936
#[test]
fn a_chat_hides_the_attachment_paths_of_phone_turns_and_keeps_the_role_of_typed_text() {
    let first = "/home/owner/.local/state/asb/phone-files/0123456789abcdef0123456789abcdef/photo (1), final.png";
    let second = r"C:\Users\owner\AppData\Local\asb\state\phone-files\fedcba9876543210fedcba9876543210\report.pdf";
    let head = "[Sent from the owner's phone (Pixel) through ASB.]";
    let files = format!(
        "Attached file: {first} (photo (1), final.png, 42 KB)\nAttached file: {second} (report.pdf, 1.2 MB)\nCheck both files."
    );
    let other = "Attached file: /secret/other/path/x.txt (x.txt, 2 KB)\nFrom another agent.";
    let fixture = Fixture::new([
        from_peer(0, "Phone", &format!("{head}\n{files}")),
        from_peer(5, "Desk", other),
        with(user(6, &*files), json!({ "origin": { "kind": "human" } })),
        user(7, other),
    ]);
    let shown = "Attached file: photo (1), final.png (42 KB)\nAttached file: report.pdf (1.2 MB)\nCheck both files.";
    let hidden = ["/home/owner", "AppData"];
    let page = valid(fixture.read(&TOOLS));
    let size = json!([{ "name": "photo (1), final.png", "size": 43008 }, { "name": "report.pdf", "size": 1_258_291 }]);
    assert_eq!(page.turns[0]["attachments"], size);
    assert!(page.turns[1..].iter().all(|turn| turn.get("attachments").is_none()));
    let head_only = format!("{head}\nCheck both files.");
    assert_eq!(field(&page, "text"), [&*head_only, other, shown, other]);
    assert_eq!(field(&page, "role"), ["peer", "peer", "user", "user"]);
    assert_hidden(&page, &hidden);
    // Without tools the lines stay, with no path.
    let plain = valid(fixture.read(&PLAIN));
    assert_eq!(plain.turns[0].get("attachments"), None);
    assert_eq!(plain.turns[0]["text"], format!("{head}\n{shown}"));
    assert_eq!(plain.turns[2..], page.turns[2..]);
    assert_hidden(&plain, &hidden);
    // A member reply: only a phone turn has files, and only with a plain name.
    let is_valid = |turn: Value| {
        let mut whole = json!({ "role": "peer", "text": "hi", "atMs": 1, "cut": false });
        whole = with(whole, turn);
        valid_chat_reply(&Lossless::from(json!({ "api": 1, "threadId": "t1", "more": false, "turns": [whole] })))
    };
    let file = |name: &str| json!([{ "name": name, "size": 10 }]);
    assert!(is_valid(json!({ "name": "Phone", "fromPhone": true, "attachments": file("a.png") })));
    assert!(!is_valid(json!({ "name": "Desk", "attachments": file("a.png") })));
    assert!(!is_valid(json!({ "name": "Phone", "fromPhone": true, "attachments": file("../a.png") })));
}

#[test]
fn the_reader_keeps_only_the_newest_turns_of_the_limit_and_sets_more_when_older_turns_exist() {
    let records: Vec<_> = (1..=40).map(|number| user(number, format!("Turn {number}"))).collect();
    let fixture = Fixture::new(records.clone());
    let one = fixture.read(&limit(1));
    assert_eq!((one.turns, one.more, one.older.is_some()), (vec![turn("user", "Turn 40", 40)], true, true));
    let newest = fixture.read(&limit(30));
    assert_eq!((field(&newest, "text"), newest.more), (numbered(11, 30).iter().map(String::as_str).collect(), true));
    write(fixture.file(), records[..3].to_vec());
    let all = fixture.read(&PLAIN);
    assert_eq!((field(&all, "text"), all.more, &all.older), (vec!["Turn 1", "Turn 2", "Turn 3"], false, &None));
}

#[test]
fn a_prompt_above_2000_code_points_has_cut_true_and_exactly_2000_code_points() {
    let long = format!("{} tail", "𝄞".repeat(MESSAGE_TEXT_LIMIT - 1));
    let fixture = Fixture::new([
        user(1, long),
        user(2, "a".repeat(MESSAGE_TEXT_LIMIT)),
        user(3, "b".repeat(MESSAGE_TEXT_LIMIT - 1)),
    ]);
    let reply = fixture.read(&PLAIN);
    let lengths: Vec<_> = field(&reply, "text").iter().map(|text| text.chars().count()).collect();
    let cuts: Vec<_> = reply.turns.iter().map(|turn| turn["cut"] == true).collect();
    assert_eq!((lengths, cuts), (vec![2000, 2000, 1999], vec![true, false, false]));
    assert!(field(&reply, "text")[0].ends_with('…'));
}

#[test]
fn the_reply_stays_under_256_kib_of_json_and_drops_the_oldest_turns_with_more_true() {
    // 2,000 control characters are 12 KB each in JSON, so 30 turns exceed the cap.
    let fixture = Fixture::new((1..=30).map(|second| user(second, "\u{1}".repeat(MESSAGE_TEXT_LIMIT))));
    let reply = fixture.read(&PLAIN);
    assert!(reply.more && (1..30).contains(&reply.turns.len()));
    assert!(bytes(&reply) <= MAX_CHAT_REPLY_BYTES);
    assert_eq!((&reply.turns.last().unwrap()["atMs"], &reply.turns[0]["cut"]), (&json!(ms(30)), &json!(false)));
    // A list that fits keeps every turn.
    write(fixture.file(), (0..30).map(|second| user(second, "short")));
    let small = fixture.read(&PLAIN);
    assert_eq!((small.turns.len(), small.more), (30, false));
}

#[test]
fn a_transcript_above_8_mib_keeps_the_more_flag_and_does_not_expose_filler() {
    let filler = |number| json!({ "type": "file-history-snapshot", "snapshot": { "n": number, "blob": format!("OLDESTMARKER{number:.<1000}") } });
    let newest = [user(2, "Newest prompt."), assistant(3, "m9", json!([text("Newest reply.")]))];
    let fixture = Fixture::new((0..12_000).map(filler).chain(newest));
    assert!(fs::metadata(fixture.file()).unwrap().len() > 8 * 1024 * 1024);
    let reply = fixture.read(&PLAIN);
    assert_eq!(
        (roles(&reply), reply.more),
        (vec!["user: Newest prompt.".into(), "assistant: Newest reply.".into()], true)
    );
    assert_hidden(&reply, &["OLDESTMARKER"]);
}

#[test]
fn the_reader_caches_no_text_between_reads() {
    let fixture = Fixture::new([user(1, "First read.")]);
    assert_eq!(roles(&fixture.read(&PLAIN)), ["user: First read."]);
    write(fixture.file(), [user(1, "Second read.")]);
    assert_eq!(roles(&fixture.read(&PLAIN)), ["user: Second read."]);
    fs::write(fixture.file(), "not json\n\n").unwrap();
    assert_eq!(fixture.read(&PLAIN).turns, Vec::<Value>::new());
}

#[test]
fn a_record_that_makes_no_turn_does_not_end_the_assistant_group_of_one_message_id() {
    let fixture = Fixture::new([
        assistant(1, "m1", json!([text("A")])),
        user(2, json!([result("t1")])),
        json!({ "type": "attachment", "timestamp": iso(3), "attachment": { "type": "hook_success", "hookName": "HOOKMARK" } }),
        with(user(4, "METAMARK"), json!({ "isMeta": true })),
        assistant(
            5,
            "m1",
            json!([text("B"), tool("s", "SendMessage", json!({ "to": "Phone", "message": "Send body." }))]),
        ),
    ]);
    let reply = fixture.read(&PLAIN);
    assert_eq!(reply.turns, [turn("assistant", "A\n\nB", 1), turn("assistant", "Send body.", 1)]);
    assert_hidden(&reply, &["MARK"]);
}

#[test]
fn a_sidechain_record_makes_no_turn_in_any_shape() {
    let side = |record| with(record, json!({ "isSidechain": true }));
    let peer = |body| json!({ "kind": "peer", "name": "Phone", "body": body });
    let fixture = Fixture::new([
        user(1, "Main prompt."),
        side(with(user(2, "x"), json!({ "origin": peer("SIDEPEERMARK") }))),
        side(
            json!({ "type": "attachment", "timestamp": iso(3), "attachment": { "type": "queued_command", "origin": peer("SIDEATTACHMARK") } }),
        ),
        side(assistant(4, "side", json!([text("SIDECHATMARK")]))),
        assistant(5, "m1", json!([text("Main reply.")])),
    ]);
    let reply = fixture.read(&PLAIN);
    assert_eq!(roles(&reply), ["user: Main prompt.", "assistant: Main reply."]);
    assert_hidden(&reply, &["SIDE"]);
}

#[test]
fn only_typed_prompts_are_user_turns_origins_skipped_tags_and_older_shape_peer_envelopes() {
    let origin = |second, kind: &str, content: &str| with(user(second, content), json!({ "origin": { "kind": kind } }));
    let envelope = |attributes, body| format!("<cross-session-message {attributes}>\n{body}\n</cross-session-message>");
    let fixture = Fixture::new([
        origin(1, "human", "Typed human prompt."),
        user(2, "Typed older prompt."),
        origin(3, "human", "<pasted_content>[Image #1]</pasted_content>"),
        origin(4, "task-notification", "<task-notification>TASKMARK</task-notification>"),
        origin(5, "task-notification", "<scheduled-task>SCHEDULEDMARK</scheduled-task>"),
        origin(6, "plugin", "<command-message>PLUGINMARK</command-message>"),
        origin(7, "human", "<bash-input>BASHTYPEMARK</bash-input>"),
        origin(8, "human", "<command-name>/compact</command-name> COMMANDTYPEMARK"),
        user(9, "<side-sessions-event>SIDEEVENTMARK</side-sessions-event>"),
        user(10, "<local-command-stdout>STDOUTTYPEMARK</local-command-stdout>"),
        origin(11, "something-else", "UNKNOWNORIGINMARK"),
        user(12, envelope("from=\"agent:abc\" from-name=\"Desk Peer\" from-session=\"abc\"", "ENVELOPEBODY")),
        user(13, envelope("from-session=\"abc\"", "NONAMEMARK")),
    ]);
    let reply = fixture.read(&PLAIN);
    assert_eq!(
        reply.turns,
        [
            turn("user", "Typed human prompt.", 1),
            turn("user", "Typed older prompt.", 2),
            turn("user", "<pasted_content>[Image #1]</pasted_content>", 3),
            json!({ "role": "peer", "name": "Desk Peer", "text": "ENVELOPEBODY", "atMs": ms(12), "cut": false }),
        ]
    );
    assert_hidden(&reply, &["MARK", "from-session", "from-name", "cross-session-message"]);
}

#[test]
fn with_tools_the_reply_adds_one_short_item_per_tool_call_its_name_its_label_its_state_and_never_its_record() {
    let mut failed = result("b2");
    failed["is_error"] = true.into();
    // Two runs, so neither is over 12: a text turn between them makes no difference to the items.
    let fixture = Fixture::new([
        user(1, "Made-up task."),
        assistant(
            2,
            "m1",
            json!([
                tool("b1", "Bash", json!({ "command": "echo COMMANDMARK", "description": "List the made-up folder" })),
                tool("b2", "Bash", json!({ "command": "echo NO-DESCRIPTION" }))
            ]),
        ),
        user(3, json!([result("b1"), failed])),
        assistant(
            4,
            "m2a",
            json!([
                tool("r1", "Read", json!({ "file_path": "/home/made-up/work/notes.txt" })),
                tool(
                    "e1",
                    "Edit",
                    json!({ "file_path": "/srv/app/src/main.mjs", "old_string": "OLDMARK", "new_string": "NEWMARK" })
                ),
                tool("w1", "Write", json!({ "file_path": "relative/out.txt", "content": "CONTENTMARK" })),
                tool("n1", "NotebookEdit", json!({ "notebook_path": "/tmp/a/b/book.ipynb" })),
                tool("g1", "Grep", json!({ "pattern": "search-term", "path": "/srv" })),
                tool("gl1", "Glob", json!({ "pattern": "**/*.mjs" })),
                tool("a1", "Agent", json!({ "description": "Review the made-up change", "prompt": "PROMPTMARK" }))
            ]),
        ),
        assistant(4, "m2b", json!([text("Middle answer.")])),
        assistant(
            4,
            "m2c",
            json!([
                tool("t1", "Task", json!({ "description": "Made-up task agent" })),
                tool("wf1", "WebFetch", json!({ "url": "https://docs.example.com/path?q=1", "prompt": "FETCHMARK" })),
                tool("wf2", "WebFetch", json!({ "url": "not a url" })),
                tool("ws1", "WebSearch", json!({ "query": "made-up query" })),
                tool("s1", "Skill", json!({ "skill": "made-up-skill" })),
                tool("sm1", "SendMessage", json!({ "to": "asb-main", "message": "SENDMARK" })),
                tool("mcp1", "mcp__ccd_turn__wrap_up", json!({ "recap": "RECAPMARK" }))
            ]),
        ),
        user(5, json!([result("r1")])),
        assistant(6, "m3", json!([tool("run1", "Bash", json!({ "description": "Still running" }))])),
    ]);
    let reply = fixture.read(&TOOLS);
    let items: Vec<_> = tools_of(&reply)
        .iter()
        .map(|item| ["name", "label", "state"].map(|key| item[key].as_str().unwrap()).join("|"))
        .collect();
    assert_eq!(
        items,
        [
            "Bash|List the made-up folder|done",
            "Bash||failed",
            "Read|work/notes.txt|done",
            // No new prompt follows these calls, only a tool_result and another assistant record.
            "Edit|src/main.mjs|running",
            "Write|relative/out.txt|running",
            "NotebookEdit|b/book.ipynb|running",
            "Grep|search-term|running",
            "Glob|**/*.mjs|running",
            "Agent|Review the made-up change|running",
            "Task|Made-up task agent|running",
            "WebFetch|docs.example.com|running",
            "WebFetch||running",
            "WebSearch|made-up query|running",
            "Skill|made-up-skill|running",
            "SendMessage|asb-main|running",
            "wrap_up||running",
            "Bash|Still running|running",
        ]
    );
    // No command, prompt, content, old or new value, URL, or result text is in the reply; no text turn for the tool records.
    assert_hidden(&reply, &["MARK", "NO-DESCRIPTION", "echo ", "not a url", "docs.example.com/path"]);
    let texts: Vec<_> = roles(&reply).into_iter().filter(|turn| !turn.starts_with("tool")).collect();
    assert_eq!(texts, ["user: Made-up task.", "assistant: Middle answer."]);
}

#[test]
fn two_parallel_calls_of_one_reply_the_first_result_leaves_the_other_call_running_without_a_new_prompt() {
    let call =
        |second, id: &str| assistant(second, "m1", json!([tool(id, "Bash", json!({ "description": "A call" }))]));
    let fixture =
        Fixture::new([user(1, "A made-up task."), call(2, "p1"), call(3, "p2"), user(4, json!([result("p1")]))]);
    assert_eq!(states(&fixture), ["done", "running"]);
}

#[test]
fn two_parallel_calls_of_one_reply_a_new_human_prompt_later_makes_the_unreported_call_stopped() {
    let calls = json!([tool("p1", "Bash", json!({})), tool("p2", "Bash", json!({}))]);
    let fixture = Fixture::new([
        user(1, "A made-up task."),
        assistant(2, "m1", calls),
        user(3, json!([result("p1")])),
        user(4, "A new made-up prompt."),
    ]);
    assert_eq!(states(&fixture), ["done", "stopped"]);
}

#[test]
fn a_later_assistant_text_of_the_same_reply_is_no_new_prompt_so_its_tool_call_still_runs() {
    let fixture = Fixture::new([
        user(1, "A made-up task."),
        assistant(2, "m1", json!([tool("p1", "Read", json!({ "file_path": "/work/a.txt" }))])),
        assistant(3, "m2", json!([text("A made-up answer.")])),
    ]);
    assert_eq!(states(&fixture), ["running"]);
}

#[test]
fn a_background_agent_call_with_no_result_runs_while_later_calls_and_results_of_other_calls_come_in() {
    let fixture = Fixture::new([
        user(1, "A made-up task."),
        assistant(2, "m1", json!([tool("a1", "Agent", json!({ "description": "Made-up background agent" }))])),
        assistant(3, "m1", json!([tool("b1", "Bash", json!({ "description": "Another call" }))])),
        user(4, json!([result("b1")])),
        assistant(5, "m3", json!([text("A made-up answer.")])),
    ]);
    assert_eq!(states(&fixture), ["running", "done"]);
}

#[test]
fn a_tool_call_with_no_result_is_stopped_after_an_idle_peer_message_turn() {
    let peer = json!({ "origin": { "kind": "peer", "name": "Desk", "body": "A made-up peer body." } });
    let fixture = Fixture::new([
        user(1, "A made-up task."),
        assistant(2, "m1", json!([tool("p1", "Bash", json!({}))])),
        with(user(3, "A made-up peer body."), peer),
    ]);
    assert_eq!(states(&fixture), ["stopped"]);
}

#[test]
fn a_queued_peer_message_while_the_session_works_leaves_the_call_running_a_later_typed_prompt_stops_it() {
    let origin = json!({ "kind": "peer", "name": "Phone", "body": "A made-up phone body." });
    let fixture = Fixture::new([
        user(1, "A made-up task."),
        assistant(2, "m1", json!([tool("q1", "Bash", json!({}))])),
        json!({ "type": "attachment", "timestamp": iso(3), "attachment": { "type": "queued_command", "origin": origin } }),
    ]);
    assert_eq!(states(&fixture), ["running"]);
    append(fixture.file(), &jsonl([user(4, "A made-up new prompt.")]));
    assert_eq!(states(&fixture), ["stopped"]);
}

#[test]
fn the_tool_label_removes_system_reminders_keeps_the_first_line_drops_control_characters_and_cuts_to_120_code_points() {
    let labels = [
        "<system-reminder>REMINDERMARK</system-reminder>First line\u{7}\nSecond line".to_owned(),
        format!("{}\nTAILMARK", "x".repeat(119)),
        "𝄞".repeat(200),
    ];
    let calls = labels.iter().map(|label| tool("a", "Bash", json!({ "description": label }))).collect();
    let fixture = Fixture::new([assistant(1, "m1", calls)]);
    let reply = fixture.read(&TOOLS);
    assert_eq!(field(&reply, "label"), ["First line", &"x".repeat(119), &"𝄞".repeat(120)]);
}

#[test]
fn without_tools_the_reply_is_exactly_the_p1_reply_of_a_transcript_that_has_tool_calls_and_the_flag_makes_no_item_without_it()
 {
    let call = tool("b1", "Bash", json!({ "command": "echo TOOLMARK", "description": "A made-up command" }));
    let fixture = Fixture::new([
        user(1, "A made-up prompt."),
        assistant(2, "m1", json!([text("A made-up reply."), call])),
        user(3, json!([result("b1")])),
    ]);
    let wanted = json!({ "turns": [turn("user", "A made-up prompt.", 1), turn("assistant", "A made-up reply.", 2)], "more": false });
    assert_eq!(js::stringify(&fixture.read(&PLAIN).to_value()), js::stringify(&wanted));
}

/// One `Read` in each reply, and a text in each reply whose number is a multiple of `texts`.
fn replies_with_tools(count: usize, texts: usize) -> Fixture {
    Fixture::new((1..=count).flat_map(|number| {
        let id = format!("t{number}");
        let mut content = vec![tool(&id, "Read", json!({ "file_path": format!("/work/f{number}.txt") }))];
        content.extend((number % texts == 0).then(|| text(&format!("Answer {number}."))));
        [assistant(number % 60, &format!("m{number}"), content.into()), user(number % 60, json!([result(&id)]))]
    }))
}

#[test]
fn tool_items_are_not_text_turns_the_limit_counts_text_turns_only() {
    let reply = replies_with_tools(35, 5).read(&ChatOptions { limit: 3, ..TOOLS });
    let texts: Vec<_> = roles(&reply).into_iter().filter(|turn| !turn.starts_with("tool")).collect();
    assert_eq!(texts, ["assistant: Answer 25.", "assistant: Answer 30.", "assistant: Answer 35."]);
    // The tool items from the first kept text turn on stay; the older ones are gone.
    assert_eq!((reply.more, tools_of(&reply).len()), (true, 10));
}

#[test]
fn at_most_40_tool_items_stay_the_newest_kept() {
    // Five runs of 10 tools, a text turn between, so no run is collapsed.
    let reply = replies_with_tools(50, 10).read(&TOOLS);
    let labels: Vec<_> = tools_of(&reply).iter().map(|tool| tool["label"].as_str().unwrap().to_owned()).collect();
    assert_eq!(labels, (11..=50).map(|number| format!("work/f{number}.txt")).collect::<Vec<_>>());
}

#[test]
fn a_run_of_more_than_12_tool_items_ends_in_one_more_item_with_the_count_of_the_rest_of_the_run() {
    let reads =
        (0..15).map(|number| tool("t", "Read", json!({ "file_path": format!("/work/f{number}.txt") }))).collect();
    let answer = assistant(4, "m2", json!([text("Made-up answer.")]));
    let fixture = Fixture::new([user(1, "Made-up task."), assistant(2, "m1", reads), answer]);
    let reply = super::valid(fixture.read(&TOOLS));
    let mut wanted = vec!["tool"; 15];
    (wanted[0], wanted[14]) = ("user", "assistant");
    assert_eq!(field(&reply, "role"), wanted);
    assert_eq!(js::stringify(&reply.turns[13]), r#"{"role":"tool","more":3}"#);
}

#[test]
fn the_256_kib_cap_drops_tool_items_first_then_the_oldest_text_turns() {
    // 30 turns of 2000 control characters are 12 KB each in JSON, so the reply exceeds the cap.
    let long = (1..=30).map(|second| user(second, "\u{1}".repeat(MESSAGE_TEXT_LIMIT)));
    let mut content: Vec<_> = (0..5).map(|_| tool("t", "Read", json!({ "file_path": "/work/f.txt" }))).collect();
    content.push(text("Newest answer."));
    let fixture = Fixture::new(long.chain([assistant(1, "m-tools", content.into())]));
    let reply = super::valid(fixture.read(&TOOLS));
    assert!(bytes(&reply) <= MAX_CHAT_REPLY_BYTES);
    // Every tool item is gone before an older text turn is dropped; the newest text turns and the answer stay.
    assert_eq!(tools_of(&reply).len(), 0);
    assert_eq!(*field(&reply, "text").last().unwrap(), "Newest answer.");
    assert!((2..31).contains(&reply.turns.len()) && reply.more);
}

#[test]
fn valid_chat_reply_takes_the_tool_items_and_every_old_reply_and_refuses_a_bad_shape_or_a_cap() {
    let tool = |extra: Value| {
        with(json!({ "role": "tool", "name": "Bash", "label": "Made-up label", "state": "done", "atMs": 1 }), extra)
    };
    let user = || json!({ "role": "user", "text": "a", "atMs": 1, "cut": false });
    let reply = |turns: Vec<Value>| json!({ "api": 1, "threadId": "x", "more": false, "turns": turns });
    let is_valid = |value: Value| valid_chat_reply(&Lossless::from(value));
    let more = || json!({ "role": "tool", "more": 3 });
    let run = |count| (0..count).map(|at_ms| tool(json!({ "atMs": at_ms })));
    assert!(is_valid(reply([user()].into_iter().chain(run(12)).chain([more(), user()]).collect())));
    for state in ["done", "failed", "running", "stopped"] {
        assert!(is_valid(reply(vec![tool(json!({ "state": state }))])), "{state}");
    }
    // The old P1 replies still pass, unchanged.
    let phone = json!({ "role": "peer", "name": "Phone", "text": "c", "atMs": 3, "cut": false, "fromPhone": true });
    assert!(is_valid(with(reply(vec![phone]), json!({ "more": true }))));
    // A tool item does not count as a text turn: 30 text turns with a run of 10 tools stay valid.
    assert!(is_valid(reply((0..30).map(|_| user()).chain(run(10)).collect())));
    let bad = [
        vec![tool(json!({ "state": "pending" }))],
        vec![tool(json!({ "extra": 1 }))],
        vec![json!({ "role": "tool", "name": "Bash", "label": "l", "state": "done" })],
        vec![tool(json!({ "name": "x".repeat(65) }))],
        vec![tool(json!({ "label": "x".repeat(121) }))],
        vec![tool(json!({ "atMs": "x" }))],
        vec![json!({ "role": "tool", "more": 0 })],
        vec![json!({ "role": "tool", "more": 1.5 })],
        vec![json!({ "role": "tool", "more": -2 })],
        vec![tool(json!({ "more": 3 }))],
        vec![json!({ "role": "tool", "more": 3, "extra": 1 })],
        run(13).chain([json!({ "role": "tool", "more": 2 })]).collect(),
        run(14).collect(),
        run(41).chain((0..29).map(|_| user())).collect(),
        (0..31).map(|_| user()).collect(),
    ];
    for turns in bad {
        assert!(!is_valid(reply(turns.clone())), "{turns:?}");
    }
}

#[test]
fn a_secret_shaped_value_in_a_bash_command_a_tool_result_or_another_input_field_is_never_in_the_reply() {
    let secret = |name: &str| format!("made-up-{name}{}", "x".repeat(40));
    let result = |id: &str, content: String| json!({ "type": "tool_result", "tool_use_id": id, "content": content });
    let fixture = Fixture::new([
        user(1, "Made-up task."),
        assistant(
            2,
            "m1",
            json!([
                tool(
                    "b1",
                    "Bash",
                    json!({ "command": format!("export TOKEN={}", secret("COMMAND")), "description": "Set the made-up token" })
                ),
                tool(
                    "e1",
                    "Edit",
                    json!({ "file_path": "/srv/app/env.txt", "old_string": secret("OLD"), "new_string": "plain" })
                ),
                tool("r1", "Read", json!({ "file_path": "/srv/app/keys.txt" }))
            ]),
        ),
        user(
            3,
            json!([
                result("b1", format!("line\n{}\nend", secret("RESULT"))),
                result("e1", "ok".into()),
                result("r1", secret("READ"))
            ]),
        ),
    ]);
    let reply = fixture.read(&TOOLS);
    assert_hidden(&reply, &["made-up-"]);
    assert_eq!(field(&reply, "label")[1..], ["Set the made-up token", "app/env.txt", "app/keys.txt"]);
}

#[test]
fn no_reply_and_no_error_of_the_reader_has_a_made_up_marker_of_the_transcript() {
    let command = tool("b1", "Bash", json!({ "command": "echo HEAPCOMMANDMARK", "description": "Made-up command" }));
    let edit = tool("e1", "Edit", json!({ "file_path": "/srv/a.txt", "old_string": "HEAPOLDMARK", "new_string": "b" }));
    // `Date.parse` refuses the object of the last record, and the error of the baseline has no text of it.
    let broken = with(user(4, "HEAPPROMPTMARK"), json!({ "timestamp": { "toString": "HEAPTIMEMARK" } }));
    let fixture = Fixture::new([
        user(1, "Made-up task."),
        assistant(2, "m1", json!([command, edit])),
        user(3, json!([{ "type": "tool_result", "tool_use_id": "b1", "content": "HEAPRESULTMARK" }])),
    ]);
    let reply = fixture.read(&TOOLS);
    assert_eq!(reply.turns.len(), 3);
    assert_hidden(&reply, &["MARK"]);
    append(fixture.file(), &jsonl([broken]));
    let error = read_claude_chat(&fixture.file(), &TOOLS).unwrap_err();
    assert_eq!(
        error,
        ChatError::Other { code: String::new(), message: "Cannot convert object to primitive value".into() }
    );
    assert!(!format!("{error:?}").contains("MARK"));
}

#[test]
fn a_sidechain_tool_use_gives_no_item_and_the_mcp_short_name_and_the_name_cut_follow_the_contract() {
    let side = assistant(
        2,
        "side",
        json!([tool("s1", "Bash", json!({ "command": "echo SIDETOOLMARK", "description": "SIDELABELMARK" }))]),
    );
    let long_name = format!("mcp__server__{}", "n".repeat(80));
    let fixture = Fixture::new([
        user(1, "Made-up task."),
        with(side, json!({ "isSidechain": true })),
        assistant(
            3,
            "m1",
            json!([
                tool("x1", &long_name, json!({ "anything": "MCPINPUTMARK" })),
                tool("x2", "mcp__server__short", json!({})),
                tool("x3", "mcp__onlyserver", json!({})),
                tool("x4", "Unknown", json!({ "file_path": "/a/b.txt", "description": "IGNOREDMARK" }))
            ]),
        ),
    ]);
    let reply = fixture.read(&TOOLS);
    let items: Vec<_> =
        tools_of(&reply).iter().map(|item| (item["name"].as_str().unwrap(), item["label"].as_str().unwrap())).collect();
    let long = "n".repeat(64);
    assert_eq!(items, [long.as_str(), "short", "mcp__onlyserver", "Unknown"].map(|name| (name, "")));
    assert_hidden(&reply, &["MARK", "/a/b.txt"]);
}

#[test]
fn the_size_cut_measures_the_collapsed_reply_so_a_run_that_fits_only_after_collapse_keeps_all_its_items() {
    // 40 tool items in one run with a big label each, plus text turns that fill the rest of the cap: the plain list is over 256 KiB, the collapsed
    // reply (12 items and one `more`) is not. A measure of the plain list would drop every tool before a text turn.
    let label = "\u{1}".repeat(120);
    let item = json!({ "role": "tool", "name": "Bash", "label": label, "state": "done", "atMs": ms(2) });
    let turn = turn("user", &"\u{1}".repeat(MESSAGE_TEXT_LIMIT), 1);
    let bytes = |texts: usize, tools: usize, rest: Option<Value>| {
        let turns =
            std::iter::repeat_n(turn.clone(), texts).chain(std::iter::repeat_n(item.clone(), tools)).chain(rest);
        bytes(&ChatPage { turns: turns.collect(), more: true, older: None })
    };
    let count = (1..)
        .take_while(|count| bytes(*count, 12, Some(json!({ "role": "tool", "more": 28 }))) <= MAX_CHAT_REPLY_BYTES)
        .count();
    assert!(bytes(count, 40, None) > MAX_CHAT_REPLY_BYTES, "the plain list is over the cap");
    let calls = (0..40).map(|_| tool("t", "Bash", json!({ "command": "hidden", "description": label }))).collect();
    let texts = (0..count).map(|_| user(1, "\u{1}".repeat(MESSAGE_TEXT_LIMIT)));
    let reply = Fixture::new(texts.chain([assistant(2, "m-tools", calls)])).read(&TOOLS);
    // All 40 tools stay (13 items after the collapse), and no text turn was dropped before them.
    assert_eq!(tools_of(&reply).len(), 13);
    assert_eq!(*reply.turns.last().unwrap(), json!({ "role": "tool", "more": 28 }));
    assert_eq!(reply.turns.len(), count + 13);
}

#[test]
fn claude_chat_pages_backwards_keeps_tool_states_and_stops_at_the_300_turn_boundary() {
    let prompt = |number: usize| user(1, format!("Turn {number}"));
    let mut records: Vec<_> = (1..=75).map(prompt).collect();
    let failed = json!([{ "type": "tool_result", "tool_use_id": "a", "is_error": true }]);
    records.splice(44..44, [assistant(1, "tools", json!([tool("a", "Read", json!({}))])), user(1, failed)]);
    let fixture = Fixture::new(records.clone());
    let texts = |page: &ChatPage| -> Vec<String> {
        page.turns
            .iter()
            .filter(|turn| turn["role"] != "tool")
            .map(|turn| turn["text"].as_str().unwrap().to_owned())
            .collect()
    };
    let first = fixture.read(&TOOLS);
    assert_eq!(field(&first, "text"), numbered(46, 30));
    append(fixture.file(), &jsonl((76..=80).map(prompt)));
    assert_eq!(texts(&fixture.read(&PLAIN)), numbered(51, 30));
    let second = fixture.read(&ChatOptions { tools: true, ..before(&first) });
    assert_eq!(texts(&second), numbered(16, 30));
    assert_eq!(tools_of(&second).iter().map(|tool| &tool["state"]).collect::<Vec<_>>(), ["failed"]);
    assert_eq!(field(&fixture.read(&before(&first)), "text"), numbered(16, 30));
    let third = fixture.read(&ChatOptions { tools: true, ..before(&second) });
    assert_eq!((field(&third, "text"), &third.older), (numbered(1, 15).iter().map(String::as_str).collect(), &None));
    let refused =
        |cursor| read_claude_chat(&fixture.file(), &ChatOptions { before: Some(cursor), ..PLAIN }).unwrap_err();
    assert_eq!(refused("bad"), ChatError::InvalidCursor);
    // The anchor still exists, but the issued byte range is shorter.
    fs::write(fixture.file(), jsonl(records[..60].to_vec())).unwrap();
    assert_eq!(refused(first.older.as_deref().unwrap()), ChatError::InvalidCursor);
    write(fixture.file(), (1..=325).map(prompt));
    let mut page = fixture.read(&PLAIN);
    let mut all = texts(&page);
    while page.older.is_some() {
        page = fixture.read(&before(&page));
        all.splice(0..0, texts(&page));
    }
    assert_eq!(all, numbered(26, 300));
}

/// No baseline test: a cursor belongs to one file, and one changed character or a part more makes it invalid.
#[test]
fn a_cursor_of_another_file_or_with_a_change_is_not_valid() {
    let records = || (1..=40).map(|number| user(1, format!("Turn {number}")));
    let (fixture, other) = (Fixture::new(records()), Fixture::new(records()));
    let older = fixture.read(&PLAIN).older.unwrap();
    let is_valid = |fixture: &Fixture, cursor: &str| {
        read_claude_chat(&fixture.file(), &ChatOptions { before: Some(cursor), ..PLAIN }).map(|page| page.turns.len())
    };
    assert_eq!(is_valid(&fixture, &older), Ok(10));
    assert_eq!(is_valid(&other, &older), Err(ChatError::InvalidCursor));
    for index in 0..older.len() {
        let mut changed = older.clone().into_bytes();
        changed[index] = if changed[index] == b'1' { b'2' } else { b'1' };
        assert_eq!(
            is_valid(&fixture, std::str::from_utf8(&changed).unwrap()),
            Err(ChatError::InvalidCursor),
            "{index}"
        );
    }
    for changed in
        [format!("{older}.x"), format!("{older}="), older[1..].to_owned(), String::new(), "é".into(), "..".into()]
    {
        assert_eq!(is_valid(&fixture, &changed), Err(ChatError::InvalidCursor), "{changed}");
    }
}

/// `claudeChatFile` has no test of its own: the routes of the server use it.
#[test]
fn the_chat_file_is_the_transcript_of_the_first_session_id_that_has_one() {
    let folder = tempfile::tempdir().unwrap();
    let project = at(&folder, "project");
    fs::create_dir(&project).unwrap();
    let id = |number: usize| format!("00000000-0000-4000-8000-{number:012}");
    write(at(&project, &format!("{}.jsonl", id(2))), [user(1, "A prompt.")]);
    let reader = ClaudeReader::default();
    let file = |ids: &[String]| claude_chat_file(&reader, folder.path().to_str().unwrap(), ids);
    assert_eq!(file(&[id(1), id(2)]), Some(at(&project, &format!("{}.jsonl", id(2)))));
    assert_eq!((file(&[id(1)]), file(&[])), (None, None));
}

/// No baseline test: an object in place of the time stops the read only for a message that makes a turn.
#[test]
fn an_older_peer_message_with_no_sender_and_a_broken_time_makes_no_turn() {
    let with_time = |text: &str| with(user(2, text), json!({ "timestamp": { "toString": 1 } }));
    let read = |text: &str| {
        let fixture = Fixture::new([user(1, "A prompt."), with_time(text)]);
        read_claude_chat(&fixture.file(), &PLAIN).map(|page| page.turns.len())
    };
    for text in ["<cross-session-message>\nText\n</cross-session-message>", "<cross-session-message from=\"a\""] {
        assert_eq!(read(text), Ok(1), "{text}");
    }
    assert!(read("<cross-session-message from=\"a\">\nText\n</cross-session-message>").is_err());
}

/// No baseline test: a file server (Samba, NFS) can hold a write lease on the transcript. The system asks for it at an open, and the read waits.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
#[test]
fn a_transcript_with_a_write_lease_of_another_program_is_read_when_the_lease_is_back() {
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    const F_SETSIG: libc::c_int = 10;
    let fixture = Fixture::new([user(1, "A prompt.")]);
    let holder = fs::File::open(fixture.file()).unwrap();
    // These calls only change the state of the open file.
    let lease = |command, value: libc::c_int| unsafe { libc::fcntl(holder.as_raw_fd(), command, value) };
    // The signal for the holder: the default one would end this process, and this one does nothing.
    assert_eq!(lease(F_SETSIG, libc::SIGURG), 0);
    // A program that starts in another test can have the file open for a moment.
    while lease(libc::F_SETLEASE, libc::F_WRLCK) != 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| read_claude_chat(&fixture.file(), &PLAIN));
        while lease(libc::F_GETLEASE, 0) == libc::F_WRLCK {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert!(!reader.is_finished());
        assert_eq!(lease(libc::F_SETLEASE, libc::F_UNLCK), 0);
        assert_eq!(reader.join().unwrap().unwrap().turns.len(), 1);
    });
}
