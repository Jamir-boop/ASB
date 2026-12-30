//! `test/asb-agy-hook.test.mjs`

use asb_core::requests::MAX_DISPLAY_TEXT;
use std::cell::RefCell;
use std::fs;
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering::Relaxed};

use asb::hook::RecordTools;
use asb::hook_agy::{agy_hook, agy_next_state, agy_title, write_agy_record};
use asb_core::folder::read_dir_sorted;
use asb_core::js::Lossless;
use asb_core::platform::{Env, Platform};
use asb_core::process::RunOptions;
use serde_json::{Value, json};

use super::{Walk, lossless, no_process, output, slow_lookup, stat_line, tools};

/// ASB takes no address with a Windows path.
const KITTY: &str = "unix:/tmp/made-up-kitty.sock";
const ID: &str = "9d482c79-a221-41ba-96c9-1c571ac0565b";
const PARENT: &str = "42b74c00-a221-41ba-96c9-1c571ac0565b";
const OTHER: &str = "5e1f0a11-a221-41ba-96c9-1c571ac0565b";
const MARKER: &str = "made-up-marker-7f3a";
const ASK: &str = r#"{"decision":"ask"}"#;

type Read<'a> = &'a dyn Fn(u32, &str) -> io::Result<String>;

/// A made-up process tree: hook -> sh 500 -> agy 400.
fn tree(pid: u32, name: &str) -> io::Result<String> {
    tree_of("agy", "4377321", pid, name)
}

fn tree_of(agent: &str, ticks: &str, pid: u32, name: &str) -> io::Result<String> {
    match (pid, name) {
        (500, "stat") => Ok(stat_line(500, "sh", 400, "111")),
        (400, "comm") => Ok(format!("{agent}\n")),
        (400, "stat") => Ok(stat_line(400, agent, 300, ticks)),
        _ => Err(no_process()),
    }
}

fn joined(folder: &str, name: &str) -> String {
    asb_core::path::join(&[folder, name])
}

/// `value` with other fields; `null` takes a field away.
fn with(mut value: Value, fields: Value) -> Value {
    for (key, field) in fields.as_object().unwrap() {
        value[key] = field.clone();
    }
    value.as_object_mut().unwrap().retain(|_, field| !field.is_null());
    value
}

struct Fixture {
    _temp: tempfile::TempDir,
    home: String,
    env: Env,
    dir: String,
    file: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_str().unwrap().to_owned();
        let env = Env::from([
            ("XDG_STATE_HOME".to_owned(), joined(&home, "state")),
            ("KITTY_WINDOW_ID".to_owned(), "2".to_owned()),
            ("KITTY_PID".to_owned(), "3280986".to_owned()),
            ("KITTY_LISTEN_ON".to_owned(), KITTY.to_owned()),
        ]);
        let dir = joined(&home, "state/asb/agy");
        let file = joined(&dir, &format!("{ID}.json"));
        Self { _temp: temp, home, env, dir, file }
    }

    fn workspace(&self) -> String {
        joined(&self.home, "ws")
    }

    fn transcript(&self) -> String {
        joined(&self.home, &format!(".gemini/antigravity-cli/brain/{ID}/transcript.jsonl"))
    }

    fn hook(&self, event: &str, fields: Value) -> Value {
        let hook = json!({ "hookEventName": event, "conversationId": ID, "workspacePaths": [self.workspace()], "cwd": self.workspace(),
            "transcriptPath": self.transcript(), "artifactDirectoryPath": joined(&self.home, ".gemini/antigravity-cli/brain"),
            "modelName": "made-up-model", "lastUserInput": format!("{MARKER} prompt"), "callerContext": format!("{MARKER} context"),
            "stepIdx": 1, "invocationNum": 1, "initialNumSteps": 0 });
        with(hook, fields)
    }

    fn tools<'a>(&'a self, read: Read<'a>) -> RecordTools<'a> {
        tools(&self.env, &self.home, Platform::Linux, read)
    }

    /// Runs the hook with this input, and gives the one reply.
    fn reply(&self, event: &str, input: &str, tools: &RecordTools) -> String {
        let (lines, reply) = output();
        agy_hook(event, |_| Ok(Some(input.to_owned())), &reply, tools, write_agy_record, |_| ());
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 1);
        lines[0].clone()
    }

    fn run(&self, event: &str, fields: Value) -> String {
        self.run_at(event, fields, 1_000)
    }

    fn run_at(&self, event: &str, fields: Value, now_ms: i64) -> String {
        let tools = RecordTools { now_ms: Some(now_ms), ..self.tools(&tree) };
        self.reply(event, &self.hook(event, fields).to_string(), &tools)
    }

    fn record(&self) -> Value {
        self.record_of(ID)
    }

    fn record_of(&self, id: &str) -> Value {
        serde_json::from_str(&fs::read_to_string(joined(&self.dir, &format!("{id}.json"))).unwrap()).unwrap()
    }

    fn names(&self) -> Vec<String> {
        read_dir_sorted(&self.dir).unwrap()
    }

    fn title(&self, input: &str, tools: &RecordTools) -> String {
        let (lines, reply) = output();
        // The largest input is the work of the reader.
        agy_title(|max| Ok(Some(input.to_owned()).filter(|text| text.len() <= max)), &reply, tools);
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 1);
        lines[0].clone()
    }
}

fn ask(name: &str) -> Value {
    json!({ "toolCall": { "id": "call-1", "name": name,
        "args": { "questions": [{ "question": format!("{MARKER} question") }], "CommandLine": format!("{MARKER} cmd") } } })
}

#[cfg(unix)]
fn file_mode(file: &str) -> u32 {
    asb_core::safe_file::mode(&fs::metadata(file).unwrap()) & 0o777
}

#[test]
fn windows_writes_a_fresh_agy_process_at_session_start_or_when_the_old_record_has_no_pid() {
    let fixture = Fixture::new();
    let (calls, walk) = (AtomicU32::new(400), Walk::new(""));
    let run = |program: &str, args: &[&str], _: &RunOptions| {
        *walk.stdout.lock().unwrap() = format!("{} 134085888000000001\r\n", calls.fetch_add(1, Relaxed));
        walk.run(program, args)
    };
    let env = Env::new();
    let tools = RecordTools {
        run: &run,
        dir: Some(&fixture.dir),
        ..tools(&env, &fixture.home, Platform::Windows, &|_, _| Err(no_process()))
    };
    let write = |event: &str| {
        let hook = json!({ "conversationId": ID, "cwd": fixture.workspace(), "hookEventName": event });
        write_agy_record(&lossless(&hook), &tools).unwrap();
        let record = fixture.record();
        assert!(["kittyWindowId", "kittyPid", "kittyListenOn"].iter().all(|key| record.get(key).is_none()));
        (record["agyPid"].as_u64().unwrap(), record["agyStartTicks"].as_str().unwrap().to_owned())
    };
    let process = |pid| (pid, "134085888000000001".to_owned());
    assert_eq!(write("SessionStart"), process(400));
    assert_eq!(write("PreInvocation"), process(400));
    assert_eq!(calls.load(Relaxed), 401);
    assert_eq!(write("SessionStart"), process(401));
    let no_pid = with(fixture.record(), json!({ "agyPid": null, "agyStartTicks": null }));
    fs::write(&fixture.file, no_pid.to_string()).unwrap();
    assert_eq!(write("PreInvocation"), process(402));
    assert_eq!(calls.load(Relaxed), 403);
}

#[test]
fn a_windows_record_has_the_time_of_the_event_and_not_of_its_process_lookup() {
    let fixture = Fixture::new();
    let started_ms = AtomicI64::new(0);
    let run = |_: &str, _: &[&str], _: &RunOptions| slow_lookup(&started_ms);
    let no_read = |_: u32, _: &str| Err(no_process());
    let tools = RecordTools {
        run: &run,
        dir: Some(&fixture.dir),
        now_ms: None,
        ..tools(&fixture.env, &fixture.home, Platform::Windows, &no_read)
    };
    let hook = json!({ "conversationId": ID, "cwd": fixture.workspace(), "hookEventName": "SessionStart" });
    write_agy_record(&lossless(&hook), &tools).unwrap();
    let record = fixture.record();
    assert!(record["stateAtMs"].as_i64().unwrap() <= started_ms.load(Relaxed), "{record}");
    assert_eq!(record["createdAtMs"], record["stateAtMs"]);
}

#[test]
fn windows_stop_replies_before_a_failed_process_lookup_and_still_writes_the_state() {
    let fixture = Fixture::new();
    let (lines, reply) = output();
    let at_lookup = Mutex::new(Vec::new());
    let run = |_: &str, _: &[&str], _: &RunOptions| {
        at_lookup.lock().unwrap().clone_from(&lines.lock().unwrap());
        Err(asb_core::process::RunError { message: "timeout".to_owned(), ..Default::default() })
    };
    let env = Env::new();
    let tools = RecordTools {
        run: &run,
        dir: Some(&fixture.dir),
        ..tools(&env, &fixture.home, Platform::Windows, &|_, _| Err(no_process()))
    };
    let hook = json!({ "hookEventName": "Stop", "conversationId": ID, "cwd": fixture.workspace(), "fullyIdle": true });
    agy_hook("Stop", |_| Ok(Some(hook.to_string())), &reply, &tools, write_agy_record, |_| panic!("no request"));
    assert_eq!(*at_lookup.lock().unwrap(), ["{}"]);
    assert_eq!(*lines.lock().unwrap(), ["{}"]);
    let record = fixture.record();
    assert_eq!(
        (record["state"].as_str(), record.get("agyPid"), record.get("agyStartTicks")),
        (Some("done"), None, None)
    );
}

#[test]
fn each_event_gives_its_state_keeps_created_at_ms_and_replies_with_the_neutral_reply() {
    let fixture = Fixture::new();
    let stop = json!({ "terminationReason": "NO_TOOL_CALL", "error": "", "fullyIdle": true, "executionNum": 1, "continuationActive": false });
    let steps = [
        ("SessionStart", json!({}), "{}", "idle"),
        ("PreInvocation", json!({}), "{}", "working"),
        ("PreToolUse", ask("ask_question"), ASK, "question"),
        ("PostToolUse", with(ask("ask_question"), json!({ "error": "" })), "{}", "working"),
        ("Stop", stop, "{}", "done"),
    ];
    for (now_ms, (event, fields, reply, state)) in (2..).map(|second| second * 1_000).zip(steps) {
        assert_eq!(fixture.run_at(event, fields, now_ms), reply);
        let saved = fixture.record();
        assert_eq!(json!([saved["state"], saved["stateAtMs"], saved["createdAtMs"]]), json!([state, now_ms, 2_000]));
    }
    let expected = json!({ "conversationId": ID, "workspace": fixture.workspace(), "state": "done", "stateAtMs": 6_000, "event": "Stop",
        "createdAtMs": 2_000, "agyPid": 400, "agyStartTicks": "4377321", "kittyWindowId": "2", "kittyPid": "3280986",
        "kittyListenOn": KITTY, "transcriptMtimePath": fixture.transcript() });
    assert_eq!(fixture.record(), expected);
}

#[test]
fn a_subagent_record_keeps_its_parent_across_events_and_saves_only_a_valid_name() {
    let fixture = Fixture::new();
    for parent in [None, Some(ID.to_uppercase()), Some("../bad-id".to_owned())] {
        fixture.run("SessionStart", json!({ "parentConversationId": parent, "agentName": "research" }));
        let saved = fixture.record();
        assert_eq!((saved.get("parentConversationId"), saved.get("agentName")), (None, None));
    }
    let parent = PARENT.to_uppercase();
    fixture.run("SessionStart", json!({ "parentConversationId": parent, "agentName": " research " }));
    let saved = fixture.record();
    assert_eq!(json!([saved["parentConversationId"], saved["agentName"]]), json!([PARENT, "research"]));
    fixture.run("PreInvocation", json!({}));
    assert_eq!(fixture.record()["parentConversationId"], PARENT);
    for name in [&*"a".repeat(81), "a\0b", "a\u{9f}b", "a\u{202e}b"] {
        fixture.run("PreInvocation", json!({ "parentConversationId": parent, "agentName": name }));
        let saved = fixture.record();
        assert_eq!((saved["parentConversationId"].as_str(), saved.get("agentName")), (Some(PARENT), None));
    }
}

#[test]
fn a_new_conversation_in_the_agy_process_of_one_working_root_conversation_is_its_subagent() {
    let fixture = Fixture::new();
    let working = |id: &str| fixture.run("PreInvocation", json!({ "conversationId": id }));
    let stop = |id: &str| fixture.run("Stop", json!({ "conversationId": id, "fullyIdle": true }));
    let start = |id: &str| {
        let _ = fs::remove_file(joined(&fixture.dir, &format!("{id}.json")));
        fixture.run("SessionStart", json!({ "conversationId": id }));
        fixture.record_of(id).get("parentConversationId").cloned()
    };
    // Parent done: no parent. Then working in another agy process: no parent.
    stop(PARENT);
    assert_eq!(start(ID), None);
    let other_tree = |pid: u32, name: &str| tree_of("agy", "999", pid, name);
    let hook = fixture.hook("PreInvocation", json!({ "conversationId": PARENT }));
    fixture.reply("PreInvocation", &hook.to_string(), &fixture.tools(&other_tree));
    assert_eq!(start(ID), None);
    // Working root in the same process: the new conversation is its subagent, and keeps it after the parent stops.
    working(PARENT);
    assert_eq!(start(ID), Some(json!(PARENT)));
    stop(PARENT);
    working(ID);
    assert_eq!(fixture.record()["parentConversationId"], PARENT);
    // A working subagent is not a parent: a third conversation goes under the root only.
    working(PARENT);
    assert_eq!(start(OTHER), Some(json!(PARENT)));
    // An old record without a parent stays a root; two working roots give no parent.
    fs::remove_file(joined(&fixture.dir, &format!("{OTHER}.json"))).unwrap();
    stop(PARENT);
    working(OTHER);
    assert_eq!(fixture.record_of(OTHER).get("parentConversationId"), None);
    working(PARENT);
    assert_eq!(start(ID), None);
}

#[test]
fn stop_with_fully_idle_false_keeps_working_an_error_gives_failed_and_other_tools_change_nothing() {
    let fixture = Fixture::new();
    fixture.run("PreInvocation", json!({}));
    fixture.run_at("Stop", json!({ "error": "", "fullyIdle": false }), 2_000);
    let saved = fixture.record();
    assert_eq!(json!([saved["state"], saved["background"]]), json!(["working", true]));
    fixture.run_at("PreInvocation", json!({}), 3_000);
    assert_eq!(fixture.record().get("background"), None);
    assert_eq!(fixture.run_at("PreToolUse", ask("run_command"), 4_000), ASK);
    assert_eq!(fixture.run_at("PostToolUse", ask("run_command"), 5_000), "{}");
    assert_eq!(fixture.run_at("PostInvocation", json!({}), 5_500), "{}");
    assert_eq!(fixture.record()["stateAtMs"], 3_000);
    fixture.run_at("Stop", json!({ "error": format!("{MARKER} error"), "fullyIdle": true }), 6_000);
    assert_eq!(fixture.record()["state"], "failed");
}

#[test]
fn no_prompt_answer_tool_input_error_model_or_artifact_text_is_in_any_record_file() {
    let fixture = Fixture::new();
    fixture.run("SessionStart", json!({}));
    fixture.run("PreToolUse", ask("ask_question"));
    fixture.run("PostToolUse", with(ask("ask_question"), json!({ "error": format!("{MARKER} error") })));
    fixture.run("Stop", json!({ "error": format!("{MARKER} error"), "fullyIdle": true }));
    assert_eq!(fixture.names().len(), 1);
    let text = fs::read_to_string(&fixture.file).unwrap();
    for word in [MARKER, "made-up-model", "lastUserInput", "callerContext", "artifact", "toolCall", "error"] {
        assert!(!text.contains(word), "{word}");
    }
}

#[cfg(unix)]
#[test]
fn the_record_folder_is_made_0700_and_the_file_0600_through_a_temporary_file() {
    let fixture = Fixture::new();
    fixture.run("SessionStart", json!({}));
    assert_eq!((file_mode(&fixture.dir), file_mode(&fixture.file)), (0o700, 0o600));
    assert_eq!(fixture.names(), [format!("{ID}.json")]);
}

#[test]
fn bad_input_a_bad_id_a_bad_workspace_an_unwritable_folder_and_an_error_still_give_the_reply() {
    let mut fixture = Fixture::new();
    let hook = |event: &str, fields: Value| fixture.hook(event, fields).to_string();
    let inputs = [
        ("PreToolUse", "not json".to_owned(), ASK),
        ("Stop", "[]".to_owned(), "{}"),
        ("PreInvocation", hook("PreInvocation", json!({ "conversationId": "../escape" })), "{}"),
        ("PreInvocation", hook("Stop", json!({})), "{}"),
        (
            "PreInvocation",
            hook("PreInvocation", json!({ "workspacePaths": ["relative"], "cwd": "also-relative" })),
            "{}",
        ),
    ];
    for (event, input, reply) in &inputs {
        assert_eq!(fixture.reply(event, input, &fixture.tools(&tree)), *reply);
    }
    // An input over the limit, and an input that cannot be read.
    for input in [Ok(None), Err(no_process())] {
        let (lines, reply) = output();
        agy_hook("PreInvocation", |_| input, &reply, &fixture.tools(&tree), write_agy_record, |_| ());
        assert_eq!(*lines.lock().unwrap(), ["{}"]);
    }
    assert!(!fs::exists(&fixture.dir).unwrap());
    fs::write(joined(&fixture.home, "flat"), "x").unwrap();
    fixture.env.insert("XDG_STATE_HOME".to_owned(), joined(&fixture.home, "flat"));
    assert_eq!(fixture.run("PreToolUse", ask("ask_question")), ASK);
    let (lines, reply) = output();
    let input = fixture.hook("PreToolUse", ask("ask_question")).to_string();
    let forced = |_: &Lossless, _: &RecordTools| Err(io::Error::other("forced"));
    agy_hook("PreToolUse", |_| Ok(Some(input)), &reply, &fixture.tools(&tree), forced, |_| panic!("no request"));
    assert_eq!(*lines.lock().unwrap(), [ASK]);
}

#[test]
fn a_grandparent_that_is_not_agy_gives_no_pid_and_bad_kitty_values_are_left_out() {
    let mut fixture = Fixture::new();
    for (name, value) in [("KITTY_WINDOW_ID", "2;rm"), ("KITTY_PID", "-1"), ("KITTY_LISTEN_ON", "tcp:localhost:1")] {
        fixture.env.insert(name.to_owned(), value.to_owned());
    }
    let hook = fixture.hook("SessionStart", json!({})).to_string();
    let bash = |pid: u32, name: &str| tree_of("bash", "4377321", pid, name);
    fixture.reply("SessionStart", &hook, &fixture.tools(&bash));
    let saved = fixture.record();
    for key in ["agyPid", "agyStartTicks", "kittyWindowId", "kittyPid", "kittyListenOn"] {
        assert_eq!(saved.get(key), None, "{key}");
    }
    fixture.env.insert("KITTY_LISTEN_ON".to_owned(), "unix:@kitty-1".to_owned());
    fixture.run("SessionStart", json!({ "transcriptPath": "/etc/passwd", "workspacePaths": [] }));
    let saved = fixture.record();
    assert_eq!(json!([saved["kittyListenOn"], saved["workspace"]]), json!(["unix:@kitty-1", fixture.workspace()]));
    assert_eq!(saved.get("transcriptMtimePath"), None);
}

#[test]
fn a_pre_tool_use_replies_before_stdin_is_read() {
    let fixture = Fixture::new();
    let (lines, reply) = output();
    let input = |_| {
        assert_eq!(*lines.lock().unwrap(), [ASK]);
        Ok(Some("null".to_owned()))
    };
    agy_hook("PreToolUse", input, &reply, &fixture.tools(&tree), write_agy_record, |_| ());
    assert_eq!(lines.lock().unwrap().len(), 1);
}

#[test]
fn ask_question_posts_its_questions_other_tools_post_none_and_a_post_comes_after_the_record() {
    let fixture = Fixture::new();
    let posted = |event: &str, tool: Value| {
        let mut bodies = Vec::new();
        let hook = fixture.hook(event, json!({ "conversationId": ID.to_uppercase(), "toolCall": tool })).to_string();
        let (lines, reply) = output();
        let post = |body: Lossless| {
            assert_eq!(fixture.record()["state"], "question");
            bodies.push(body.to_value());
        };
        agy_hook(event, |_| Ok(Some(hook)), &reply, &fixture.tools(&tree), write_agy_record, post);
        assert_eq!(*lines.lock().unwrap(), [if event == "PreToolUse" { ASK } else { "{}" }]);
        bodies
    };
    let fruit = json!({ "question": "Pick a fruit", "options": ["Kiwi", "Plum"], "is_multi_select": false });
    let toppings = json!({ "question": "Pick toppings", "options": ["Salt", "Lime"], "is_multi_select": true });
    let sent_fruit = json!({ "question": "Pick a fruit", "options": [{ "label": "Kiwi" }, { "label": "Plum" }], "multiSelect": false });
    let sent_toppings = json!({ "question": "Pick toppings", "options": [{ "label": "Salt" }, { "label": "Lime" }], "multiSelect": true });
    let tool = |questions: Value| json!({ "id": "c1", "name": "ask_question", "args": { "questions": questions } });
    let body = |questions: Value| json!({ "provider": "antigravity", "sessionKey": ID, "question": { "questions": questions } });
    assert_eq!(posted("PreToolUse", tool(json!([fruit]))), [body(json!([sent_fruit]))]);
    assert_eq!(posted("PreToolUse", tool(json!([fruit, toppings]))), [body(json!([sent_fruit, sent_toppings]))]);
    assert!(posted("PreToolUse", json!({ "id": "c3", "name": "read_file", "args": { "Path": "/tmp/a" } })).is_empty());
    assert!(posted("PostToolUse", json!({ "id": "c1", "name": "ask_question", "args": {} })).is_empty());
}

#[test]
fn the_three_approval_tools_post_cards_with_no_content_and_no_edit_text() {
    let fixture = Fixture::new();
    let bodies = RefCell::new(Vec::new());
    for (name, args) in [
        (
            "run_command",
            json!({ "CommandLine": "touch asb-probe.txt", "WaitMsBeforeAsync": 5000, "toolSummary": "Touch" }),
        ),
        ("write_file", json!({ "Path": "/tmp/ws/a.txt", "Content": "secret-content-xyz" })),
        ("edit_file", json!({ "Path": "/tmp/ws/b.txt", "Target": "secret-old", "Replacement": "secret-new" })),
        ("read_file", json!({ "Path": "/tmp/ws/c.txt" })),
        ("run_command", json!({ "CommandLine": "echo \u{202e}bad" })),
        ("write_file", json!({ "Path": "p".repeat(MAX_DISPLAY_TEXT + 1) })),
        ("run_command", json!({ "CommandLine": "\u{202e}" })),
    ] {
        let tool =
            json!({ "conversationId": ID.to_uppercase(), "toolCall": { "id": "t1", "name": name, "args": args } });
        let hook = fixture.hook("PreToolUse", tool).to_string();
        let (lines, reply) = output();
        let post = |body: Lossless| bodies.borrow_mut().push(body.to_value());
        agy_hook("PreToolUse", |_| Ok(Some(hook)), &reply, &fixture.tools(&tree), write_agy_record, post);
        assert_eq!(*lines.lock().unwrap(), [ASK]);
    }
    let shown = |label: &str, text: &str| json!({ "label": label, "text": text, "mono": label != "Size" });
    let body = |title: &str, display: Value| json!({ "provider": "antigravity", "sessionKey": ID, "approval": { "kind": "tool", "title": title, "display": display, "note": false, "allowAlwaysLabel": "Always allow" } });
    let new_file = json!([shown("File", "/tmp/ws/a.txt"), shown("Size", "18 characters")]);
    let cut_file =
        json!([shown("File", &format!("{}…", "p".repeat(MAX_DISPLAY_TEXT - 1))), shown("Size", "0 characters")]);
    assert_eq!(
        *bodies.borrow(),
        [
            body("Allow a shell command?", json!([shown("Command", "touch asb-probe.txt")])),
            body("Allow a new file?", new_file),
            body("Allow a file edit?", json!([shown("File", "/tmp/ws/b.txt")])),
            body("Allow a shell command?", json!([shown("Command", "echo bad")])),
            body("Allow a new file?", cut_file),
        ]
    );
    // Their events change no state.
    for name in ["run_command", "edit_file", "write_file"] {
        for event in ["PreToolUse", "PostToolUse"] {
            assert_eq!(
                agy_next_state(&lossless(&json!({ "hookEventName": event, "toolCall": { "name": name } }))),
                None
            );
        }
    }
}

#[cfg(unix)]
mod mailbox {
    use std::os::unix::fs::symlink;
    use std::time::SystemTime;

    use asb_core::safe_file::set_mode;

    use super::*;

    const INPUT: &str = "16a48bd1-8ff3-41c6-8c77-fd1124d4aa7a";
    const BODY: &str = "[ASB Bridge peer message from fixture.]\nSecond\tline";

    struct Mailbox {
        fixture: Fixture,
        dir: String,
    }

    impl Mailbox {
        fn new() -> Self {
            let mut fixture = Fixture::new();
            fixture.env.insert("XDG_RUNTIME_DIR".to_owned(), fixture.home.clone());
            let dir = joined(&fixture.home, "asb-agy-mailbox");
            asb_core::safe_file::create_private_dir(&dir).unwrap();
            Self { fixture, dir }
        }

        fn file(&self, end: &str) -> String {
            joined(&self.dir, &format!("{ID}.{end}"))
        }

        fn write(&self, end: &str, text: &str) {
            fs::write(self.file(end), text).unwrap();
            set_mode(self.file(end), 0o600).unwrap();
        }

        fn put(&self) {
            self.write("msg", &json!({ "id": INPUT, "text": BODY }).to_string());
        }

        fn stop(&self) -> String {
            self.fixture.run("Stop", json!({ "fullyIdle": true }))
        }

        fn waiting_id(&self) -> Value {
            serde_json::from_str::<Value>(&fs::read_to_string(self.file("msg")).unwrap()).unwrap()["id"].clone()
        }
    }

    fn answer() -> String {
        json!({ "decision": "continue", "reason": BODY }).to_string()
    }

    #[test]
    fn stop_claims_once_after_the_record_write_and_its_next_stop_leaves_the_next_message() {
        let mailbox = Mailbox::new();
        mailbox.put();
        let (first, second) = std::thread::scope(|scope| {
            let (first, second) = (scope.spawn(|| mailbox.stop()), scope.spawn(|| mailbox.stop()));
            (first.join().unwrap(), second.join().unwrap())
        });
        let mut replies = [first, second];
        replies.sort();
        assert_eq!(replies, [answer(), "{}".to_owned()]);
        assert_eq!(mailbox.fixture.record()["event"], "Stop");
        assert_eq!(fs::read_to_string(mailbox.file("taken")).unwrap(), INPUT);
        assert_eq!(file_mode(&mailbox.file("taken")), 0o600);
        // Two concurrent stops can use up the guard. Set it again to test the next stop in order.
        mailbox.write("continued", "");
        fs::remove_file(mailbox.file("taken")).unwrap();
        mailbox.put();
        assert_eq!(mailbox.stop(), "{}");
        assert_eq!(mailbox.waiting_id(), INPUT);
        assert!(!fs::exists(mailbox.file("continued")).unwrap());
        assert_eq!(mailbox.stop(), answer());
    }

    #[test]
    fn stop_skips_an_active_continuation_and_stays_neutral_on_unsafe_files_and_every_fault() {
        let mailbox = Mailbox::new();
        let fixture = &mailbox.fixture;
        mailbox.put();
        assert_eq!(fixture.run("Stop", json!({ "fullyIdle": true, "continuationActive": true })), "{}");
        assert_eq!(fixture.run("PreInvocation", json!({})), "{}");
        let (lines, reply) = output();
        let input = fixture.hook("Stop", json!({ "fullyIdle": true })).to_string();
        let fault = |_: &Lossless, _: &RecordTools| Err(io::Error::other("fixture"));
        agy_hook("Stop", |_| Ok(Some(input)), &reply, &fixture.tools(&tree), fault, |_| ());
        assert_eq!(*lines.lock().unwrap(), ["{}"]);
        assert_eq!(mailbox.waiting_id(), INPUT);
        set_mode(&mailbox.dir, 0o755).unwrap();
        assert_eq!(mailbox.stop(), "{}");
        set_mode(&mailbox.dir, 0o700).unwrap();
        // A link to a file elsewhere: that file stays.
        let outside = joined(&fixture.home, "untouched");
        fs::rename(mailbox.file("msg"), &outside).unwrap();
        symlink(&outside, mailbox.file("msg")).unwrap();
        assert_eq!(mailbox.stop(), "{}");
        assert!(fs::read_to_string(&outside).unwrap().contains(INPUT));
        mailbox.write("msg", &"x".repeat(16 * 1024 + 1));
        assert_eq!(mailbox.stop(), "{}");
        mailbox.put();
        fs::File::open(mailbox.file("msg")).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(mailbox.stop(), "{}");
        for text in ["not json".to_owned(), json!({ "id": INPUT, "text": "bad\u{9b}" }).to_string()] {
            mailbox.write("msg", &text);
            assert_eq!(mailbox.stop(), "{}");
        }
        mailbox.put();
        asb_core::safe_file::create_private_dir(mailbox.file("taken")).unwrap();
        assert_eq!(mailbox.stop(), "{}");
        assert_eq!(read_dir_sorted(&mailbox.dir).unwrap(), [format!("{ID}.taken")]);
    }

    #[test]
    fn stop_replaces_a_stale_taken_marker_and_continues_with_the_new_input() {
        let mailbox = Mailbox::new();
        mailbox.put();
        mailbox.write("taken", "previous");
        assert_eq!(mailbox.stop(), answer());
        assert_eq!(fs::read_to_string(mailbox.file("taken")).unwrap(), INPUT);
        assert_eq!(file_mode(&mailbox.file("taken")), 0o600);
        assert_eq!(read_dir_sorted(&mailbox.dir).unwrap(), [format!("{ID}.continued"), format!("{ID}.taken")]);
    }
}

#[cfg(unix)]
#[test]
fn the_title_command_writes_the_title_file_skips_an_equal_title_and_replaces_another_one() {
    use std::os::unix::fs::MetadataExt as _;
    let fixture = Fixture::new();
    let file = joined(&fixture.dir, &format!("{ID}.title"));
    let title = |id: &str, title: &str| {
        let input = json!({ "conversation_id": id, "conversation_title": title, "workspace": fixture.workspace() });
        fixture.title(&input.to_string(), &fixture.tools(&tree))
    };
    let identity = || {
        let info = fs::metadata(&file).unwrap();
        (info.ino(), info.mtime(), info.mtime_nsec())
    };
    assert_eq!(title(&ID.to_uppercase(), "  asb-agy-w  "), "asb-agy-w");
    assert_eq!((file_mode(&fixture.dir), file_mode(&file)), (0o700, 0o600));
    assert_eq!(fs::read_to_string(&file).unwrap(), "asb-agy-w");
    let first = identity();
    assert_eq!(title(ID, "asb-agy-w"), "asb-agy-w");
    assert_eq!(identity(), first);
    assert_eq!(title(ID, "renamed-session"), "renamed-session");
    assert_eq!(fs::read_to_string(&file).unwrap(), "renamed-session");
}

#[test]
fn the_title_command_writes_no_file_and_prints_a_fallback_for_bad_input() {
    let fixture = Fixture::new();
    let workspace = joined(&fixture.home, "my-ws");
    let with_title =
        |title: &str| json!({ "conversation_id": ID, "conversation_title": title, "workspace": workspace }).to_string();
    let long = json!({ "conversation_id": ID, "conversation_title": "valid-name", "workspace": workspace, "pad": "x".repeat(65 * 1024) });
    for (input, expected) in [
        (json!({ "conversation_id": ID, "workspace": workspace }).to_string(), "agy · my-ws"),
        (json!({ "conversation_id": ID, "conversation_title": "   ", "cwd": workspace }).to_string(), "agy · my-ws"),
        (with_title(&"a".repeat(201)), "agy · my-ws"),
        (with_title("bell\u{7}here"), "agy · my-ws"),
        (with_title("bidi\u{202e}here"), "agy · my-ws"),
        (with_title("valid-name").replace(ID, "../escape"), "agy · my-ws"),
        ("not json {".to_owned(), "agy"),
        (long.to_string(), "agy"),
        (json!({ "conversation_id": ID, "workspace": "relative-path", "cwd": "also-relative" }).to_string(), "agy"),
        (json!({ "conversation_id": ID }).to_string(), "agy"),
    ] {
        assert_eq!(fixture.title(&input, &fixture.tools(&tree)), expected, "{input:.200}");
    }
    assert!(!fs::exists(&fixture.dir).unwrap());
}

#[cfg(unix)]
#[test]
fn the_title_command_refreshes_the_record_of_a_resumed_conversation_from_a_new_agy_process() {
    use std::os::unix::fs::MetadataExt as _;
    let fixture = Fixture::new();
    let stale = json!({ "conversationId": ID, "workspace": fixture.workspace(), "state": "working", "stateAtMs": 500, "event": "PreInvocation",
        "createdAtMs": 12345, "agyPid": 399, "agyStartTicks": "111", "kittyWindowId": "1", "kittyPid": "1111", "kittyListenOn": "unix:/old.sock",
        "parentConversationId": PARENT, "agentName": "research", "transcriptMtimePath": fixture.transcript() })
    .to_string();
    let input = |id: &str, title: &str| {
        json!({ "conversation_id": id, "conversation_title": title, "workspace": fixture.workspace() }).to_string()
    };
    asb_core::safe_file::create_private_dir(&fixture.dir).unwrap();
    fs::write(&fixture.file, &stale).unwrap();
    let tools = RecordTools { now_ms: Some(9_000), ..fixture.tools(&tree) };
    // A new agy process (PID 400) replaces the dead process and the kitty fields, and keeps the workspace and session fields.
    assert_eq!(fixture.title(&input(&ID.to_uppercase(), "asb-agy-w"), &tools), "asb-agy-w");
    let expected = json!({ "conversationId": ID, "workspace": fixture.workspace(), "state": "idle", "stateAtMs": 9_000, "event": "SessionStart",
        "createdAtMs": 12345, "parentConversationId": PARENT, "agentName": "research", "agyPid": 400, "agyStartTicks": "4377321",
        "kittyWindowId": "2", "kittyPid": "3280986", "kittyListenOn": KITTY,
        "transcriptMtimePath": fixture.transcript() });
    assert_eq!(fixture.record(), expected);
    assert_eq!(fs::read_to_string(joined(&fixture.dir, &format!("{ID}.title"))).unwrap(), "asb-agy-w");
    // The same agy process leaves the record as it is.
    let identity = || {
        let info = fs::metadata(&fixture.file).unwrap();
        (fs::read(&fixture.file).unwrap(), info.ino(), info.mtime(), info.mtime_nsec())
    };
    let before = identity();
    assert_eq!(fixture.title(&input(ID, "renamed"), &tools), "renamed");
    assert_eq!(identity(), before);
    // No agy process above, or no record at all: no record is written.
    fs::write(&fixture.file, &stale).unwrap();
    let no_agy = |pid: u32, name: &str| if name == "comm" { Err(no_process()) } else { tree(pid, name) };
    assert_eq!(fixture.title(&input(ID, "no-proc"), &RecordTools { read: &no_agy, ..tools }), "no-proc");
    assert_eq!(fs::read_to_string(&fixture.file).unwrap(), stale);
    fs::remove_file(&fixture.file).unwrap();
    assert_eq!(fixture.title(&input(ID, "no-record"), &tools), "no-record");
    assert_eq!(fixture.names(), [format!("{ID}.title")]);
    // Windows never writes a record from the title command.
    fs::write(&fixture.file, &stale).unwrap();
    let no_title = json!({ "conversation_id": ID, "workspace": fixture.workspace() }).to_string();
    let windows = RecordTools { platform: Platform::Windows, ..tools };
    assert_eq!(fixture.title(&no_title, &windows), "agy · ws");
    assert_eq!(fs::read_to_string(&fixture.file).unwrap(), stale);
    assert!(!fs::exists(joined(&fixture.home, "AppData")).unwrap());
}

#[test]
fn the_title_command_never_stores_or_prints_other_fields() {
    let fixture = Fixture::new();
    let secrets = ["owner-secret@example.invalid", "quota-token-9999", "secret-model-xyz"];
    let input = json!({ "conversation_id": ID, "conversation_title": "safe-name", "workspace": fixture.workspace(), "email": secrets[0],
        "quota": { "remaining": secrets[1] }, "model": secrets[2] });
    assert_eq!(fixture.title(&input.to_string(), &fixture.tools(&tree)), "safe-name");
    let name = format!("{ID}.title");
    assert_eq!(fixture.names(), [&*name]);
    assert_eq!(fs::read_to_string(joined(&fixture.dir, &name)).unwrap(), "safe-name");
}
