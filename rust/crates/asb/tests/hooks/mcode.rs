//! `test/mcode-hook.test.mjs`, and the hook tests of `test/mcode-windows.test.mjs`.

use asb_core::requests::MAX_DISPLAY_TEXT;
use std::cell::RefCell;
use std::fs;
use std::io;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};

use asb::hook::RecordTools;
use asb::hook_mcode::{mcode_hook, write_mcode_record};
use asb_core::folder::read_dir_sorted;
use asb_core::js::Lossless;
use asb_core::platform::{Env, Platform};
use asb_core::process::RunOptions;
use serde_json::{Value, json};

use super::{Walk, lossless, no_process, slow_lookup, stat_line, tools};

const NEUTRAL: &str = "{}";
/// An absolute folder of each system.
const WORK: &str = if cfg!(windows) { r"C:\work\demo" } else { "/work/demo" };

fn id() -> String {
    format!("mvs_{}", "a".repeat(32))
}

/// A made-up process tree: the hook process -> mcode -> shell 300.
fn tree(
    mcode: u32,
    ticks: &'static str,
    command_line: &'static str,
) -> impl Fn(u32, &str) -> io::Result<String> + use<> {
    move |pid, name| match name {
        "stat" if pid == 500 => Ok(stat_line(500, "node", mcode, "1")),
        "stat" if pid == mcode => Ok(stat_line(mcode, "mcode", 300, ticks)),
        "cmdline" if pid == mcode => Ok(command_line.to_owned()),
        "environ" if pid == mcode => {
            Ok("HOME=/x\0KITTY_WINDOW_ID=7\0KITTY_PID=3100\0KITTY_LISTEN_ON=unix:/tmp/made-up-kitty.sock\0".to_owned())
        }
        _ => Err(no_process()),
    }
}

const MCODE: &str = "/usr/bin/mcode\0--session\0x\0";

struct Fixture {
    _temp: tempfile::TempDir,
    dir: String,
    env: Env,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_str().unwrap().to_owned();
        Self { _temp: temp, dir, env: Env::new() }
    }

    fn file(&self, end: &str) -> String {
        asb_core::path::join(&[&self.dir, &format!("{}{end}", id())])
    }

    fn tools<'a>(&'a self, read: &'a dyn Fn(u32, &str) -> io::Result<String>, now_ms: i64) -> RecordTools<'a> {
        RecordTools { dir: Some(&self.dir), now_ms: Some(now_ms), ..tools(&self.env, &self.dir, Platform::Linux, read) }
    }

    /// Runs the hook of an event with the real record, and gives the reply and the bodies for the engine.
    fn run(&self, event: &str, fields: Value, now_ms: i64) -> (String, Vec<Value>) {
        let read = tree(400, "4377321", MCODE);
        let mut posted = Vec::new();
        let post = |body: Lossless| posted.push(body.to_value());
        let input = hook(event, fields).to_string();
        let reply = mcode_hook(Some(event), |_| Ok(Some(input)), &self.tools(&read, now_ms), write_mcode_record, post);
        (reply.unwrap(), posted)
    }

    fn json(&self, end: &str) -> Value {
        serde_json::from_str(&fs::read_to_string(self.file(end)).unwrap()).unwrap()
    }
}

fn hook(event: &str, fields: Value) -> Value {
    let mut hook = json!({ "hook_event_name": event, "session_id": id(), "cwd": WORK });
    hook.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    hook
}

/// Runs the hook with no record, and gives the reply and the bodies for the engine.
fn posted_of(event: &str, fields: Value) -> (String, Vec<Value>) {
    let (env, posted) = (Env::new(), RefCell::new(Vec::new()));
    let no_read = |_: u32, _: &str| Err(no_process());
    let input = hook(event, fields).to_string();
    let written = RefCell::new(0);
    let write = |_: &Lossless, _: &RecordTools| {
        *written.borrow_mut() += 1;
        Ok(None)
    };
    let post = |body: Lossless| posted.borrow_mut().push(body.to_value());
    let tools = tools(&env, "/home/made-up", Platform::Linux, &no_read);
    let reply = mcode_hook(Some(event), |_| Ok(Some(input)), &tools, write, post);
    assert_eq!(written.take(), 1);
    (reply.unwrap(), posted.take())
}

fn step(fields: Value) -> Value {
    let mut step = json!({ "header": "Synthetic header", "question": "Synthetic: which color?", "description": "Made-up",
        "options": [{ "id": "a", "label": "Teal", "description": "Cool" }, { "label": "Amber", "recommended": true }] });
    step.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    step
}

fn ask(steps: Value) -> Value {
    json!({ "tool_name": "ask_user", "tool_input": { "steps": steps } })
}

#[test]
fn hook_records_keep_the_kitty_fields_of_the_live_mcode_process_on_every_event() {
    let fixture = Fixture::new();
    for (now_ms, event) in (1000..).zip(["SessionStart", "UserPromptSubmit", "Stop"]) {
        fixture.run(event, json!({}), now_ms);
        let record = fixture.json(".json");
        let fields = ["agyPid", "agyStartTicks", "kittyWindowId", "kittyPid", "kittyListenOn"].map(|key| &record[key]);
        assert_eq!(json!(fields), json!([400, "4377321", "7", "3100", "unix:/tmp/made-up-kitty.sock"]), "{event}");
    }
}

#[test]
fn a_resumed_session_replaces_the_dead_mcode_process_of_an_earlier_run() {
    let fixture = Fixture::new();
    let old = json!({ "conversationId": id(), "workspace": WORK, "state": "done", "stateAtMs": 1, "event": "Stop", "createdAtMs": 1,
        "agyPid": 999, "agyStartTicks": "11", "kittyWindowId": "7" });
    fs::write(fixture.file(".json"), old.to_string()).unwrap();
    let read = tree(401, "5000000", MCODE);
    let input = lossless(&hook("SessionStart", json!({})));
    let record = write_mcode_record(&input, &fixture.tools(&read, 2000)).unwrap().unwrap().to_value();
    assert_eq!(json!([record["agyPid"], record["agyStartTicks"], record["createdAtMs"]]), json!([401, "5000000", 1]));
    assert_eq!(fixture.json(".json"), record);
}

#[test]
fn the_live_mcode_renames_its_process_to_minimax_code_and_the_hook_still_finds_it() {
    let fixture = Fixture::new();
    let read = tree(402, "6000000", "minimax-code\0");
    let input = lossless(&hook("SessionStart", json!({})));
    let record = write_mcode_record(&input, &fixture.tools(&read, 3000)).unwrap().unwrap().to_value();
    assert_eq!(
        json!([record["agyPid"], record["agyStartTicks"], record["kittyWindowId"]]),
        json!([402, "6000000", "7"])
    );
}

#[test]
fn an_ask_user_event_saves_its_time_before_the_question_goes_out_and_later_events_keep_it() {
    let fixture = Fixture::new();
    fixture.run("UserPromptSubmit", json!({ "prompt": "x" }), 1000);
    assert!(!fs::exists(fixture.file(".ask.json")).unwrap());
    let read = tree(400, "4377321", MCODE);
    let input = hook("PreToolUse", ask(json!([step(json!({}))]))).to_string();
    let mut seen = Vec::new();
    let post = |_| seen.push(fixture.json(".ask.json"));
    mcode_hook(Some("PreToolUse"), |_| Ok(Some(input)), &fixture.tools(&read, 2000), write_mcode_record, post);
    assert_eq!(seen, [json!({ "askAtMs": 2000 })]);
    fixture.run("PostToolUse", json!({ "tool_name": "ask_user", "tool_input": {}, "tool_response": "x" }), 3000);
    fixture.run("Stop", json!({}), 4000);
    assert_eq!(fixture.json(".ask.json"), json!({ "askAtMs": 2000 }));
    #[cfg(unix)]
    assert_eq!(asb_core::safe_file::mode(&fs::metadata(fixture.file(".ask.json")).unwrap()) & 0o777, 0o600);
    assert_eq!(asb_core::mcode::live::read_mcode_ask_at_ms(&fixture.dir, &id(), Platform::CURRENT), Some(2000.0));
    assert_eq!(fixture.json(".json")["stateAtMs"], 4000);
    // A logout deletes it with the record.
    fixture.run("SessionEnd", json!({ "reason": "logout" }), 5000);
    assert!(read_dir_sorted(&fixture.dir).unwrap().is_empty());
}

#[test]
fn session_end_keeps_the_record_and_deletes_it_only_on_logout_or_archive() {
    let fixture = Fixture::new();
    let is_kept = |fields: Value| {
        fs::write(fixture.file(".json"), json!({ "conversationId": id(), "workspace": WORK }).to_string()).unwrap();
        fs::write(fixture.file(".wt.json"), "{}").unwrap();
        assert_eq!(fixture.run("SessionEnd", fields, 1), (NEUTRAL.to_owned(), Vec::new()));
        let kept = fs::exists(fixture.file(".json")).unwrap();
        assert_eq!(fs::exists(fixture.file(".wt.json")).unwrap(), kept);
        kept
    };
    for reason in ["idle_timeout", "other", "clear", "resume", "made-up"] {
        assert!(is_kept(json!({ "reason": reason })), "{reason}");
    }
    assert!(is_kept(json!({})));
    assert!(!is_kept(json!({ "reason": "logout" })) && !is_kept(json!({ "reason": "archive" })));
}

#[test]
fn an_ask_user_event_sends_the_question_shape_of_asb_and_bad_input_sends_nothing() {
    let sizes = step(
        json!({ "question": "  Synthetic: which sizes?  ", "header": "h".repeat(120), "selectionMode": "multiple",
        "options": [{ "label": "S" }, { "label": " M " }] }),
    );
    let mut input = ask(json!([step(json!({})), sizes]));
    input["tool_input"]["title"] = json!("T");
    let questions = json!([
        { "question": "Synthetic: which color?", "header": "Synthetic header",
            "options": [{ "label": "Teal", "description": "Cool" }, { "label": "Amber" }], "multiSelect": false },
        { "question": "Synthetic: which sizes?", "header": "h".repeat(100), "options": [{ "label": "S" }, { "label": "M" }],
            "multiSelect": true }]);
    let body = json!({ "provider": "mcode", "sessionKey": id(), "question": { "questions": questions } });
    assert_eq!(posted_of("PreToolUse", input), (NEUTRAL.to_owned(), vec![body]));
    let labels = |count: usize| (0..count).map(|index| json!({ "label": format!("L{index}") })).collect::<Vec<_>>();
    let good = || step(json!({}));
    for input in [
        json!({}),
        json!({ "steps": [] }),
        json!({ "steps": [good(), good(), good(), good(), good()] }),
        json!({ "steps": [step(json!({ "options": labels(1) }))] }),
        json!({ "steps": [step(json!({ "options": labels(5) }))] }),
        json!({ "steps": [step(json!({ "question": "" }))] }),
        json!({ "steps": [step(json!({ "question": "Bell\u{7}" }))] }),
        json!({ "steps": [step(json!({ "options": [{ "label": "Same" }, { "label": "Same" }] }))] }),
        json!({ "mode": "feature-enable", "steps": [good()] }),
        json!({ "steps": [step(json!({ "options": [{ "label": 3 }, { "label": "B" }] }))] }),
        json!("text"),
    ] {
        let sent = posted_of("PreToolUse", json!({ "tool_name": "ask_user", "tool_input": input }));
        assert_eq!(sent, (NEUTRAL.to_owned(), Vec::new()), "{input}");
    }
    let other = posted_of("PreToolUse", json!({ "tool_name": "bash", "tool_input": { "command": "ls" } }));
    assert_eq!(other, (NEUTRAL.to_owned(), Vec::new()));
}

#[test]
fn a_permission_request_sends_the_tool_name_and_its_command_or_file_and_never_a_decision() {
    let shown = |label: &str, text: &str| json!({ "label": label, "text": text, "mono": true });
    for (tool, input, detail) in [
        ("bash", json!({ "command": "ls -la" }), Some(shown("Command", "ls -la"))),
        (
            "write",
            json!({ "path": "/work/demo/a.txt", "content": "secret text" }),
            Some(shown("File", "/work/demo/a.txt")),
        ),
        (
            "edit",
            json!({ "file_path": "/work/demo/b.txt", "old_string": "x", "new_string": "y" }),
            Some(shown("File", "/work/demo/b.txt")),
        ),
        ("mcp__made_up__tool", json!({ "query": "private words" }), None),
    ] {
        let display: Vec<_> = [shown("Tool", tool)].into_iter().chain(detail).collect();
        let approval = json!({ "kind": "tool", "title": format!("Allow {tool}?"), "display": display, "note": false,
            "allowLabel": "Allow", "allowAlwaysLabel": "Always allow matching actions" });
        let body = json!({ "provider": "mcode", "sessionKey": id(), "approval": approval });
        let fields = json!({ "tool_name": tool, "tool_input": input, "agent_type": "main" });
        assert_eq!(posted_of("PermissionRequest", fields), (NEUTRAL.to_owned(), vec![body]));
    }
    // Hidden characters are stripped and oversized targets are truncated; an empty target leaves only the Tool row.
    for (tool, input, detail) in [
        ("bash", json!({ "command": "rm\u{202e} x" }), Some(shown("Command", "rm x"))),
        ("bash", json!({ "command": "" }), None),
        (
            "write",
            json!({ "path": "x".repeat(MAX_DISPLAY_TEXT + 1) }),
            Some(shown("File", &format!("{}…", "x".repeat(MAX_DISPLAY_TEXT - 1)))),
        ),
    ] {
        let display: Vec<_> = [shown("Tool", tool)].into_iter().chain(detail).collect();
        let approval = json!({ "kind": "tool", "title": format!("Allow {tool}?"), "display": display, "note": false,
            "allowLabel": "Allow", "allowAlwaysLabel": "Always allow matching actions" });
        let body = json!({ "provider": "mcode", "sessionKey": id(), "approval": approval });
        let sent = posted_of("PermissionRequest", json!({ "tool_name": tool, "tool_input": input }));
        assert_eq!(sent, (NEUTRAL.to_owned(), vec![body]), "{tool}");
    }
    for (tool, input) in [("bad name!", json!({})), ("", json!({}))] {
        let sent = posted_of("PermissionRequest", json!({ "tool_name": tool, "tool_input": input }));
        assert_eq!(sent, (NEUTRAL.to_owned(), Vec::new()), "{tool}");
    }
}

#[test]
fn a_subagent_tool_event_writes_no_record_and_opens_no_request() {
    let fixture = Fixture::new();
    fixture.run("UserPromptSubmit", json!({ "prompt": "x" }), 1000);
    let child =
        json!({ "session_id": format!("mvs_{}", "b".repeat(32)), "agent_id": "agent-1", "agent_type": "explore" });
    for (event, mut fields) in [
        ("PreToolUse", ask(json!([step(json!({}))]))),
        ("PermissionRequest", json!({ "tool_name": "bash", "tool_input": { "command": "ls" } })),
        ("PostToolUse", json!({ "tool_name": "bash", "tool_input": {}, "tool_response": "x" })),
    ] {
        fields.as_object_mut().unwrap().extend(child.as_object().unwrap().clone());
        assert_eq!(fixture.run(event, fields, 2000), (NEUTRAL.to_owned(), Vec::new()));
    }
    assert_eq!(read_dir_sorted(&fixture.dir).unwrap(), [format!("{}.json", id())]);
    assert_eq!(fixture.json(".json")["stateAtMs"], 1000);
}

#[cfg(unix)]
#[test]
fn the_stop_hook_takes_a_bridge_message_once_names_it_in_taken_and_refuses_other_ids() {
    let mut fixture = Fixture::new();
    fixture.env.insert("XDG_RUNTIME_DIR".to_owned(), fixture.dir.clone());
    let mailbox = asb_core::path::join(&[&fixture.dir, "asb-mcode-mailbox"]);
    asb_core::safe_file::create_private_dir(&mailbox).unwrap();
    let file = |end: &str| asb_core::path::join(&[&mailbox, &format!("{}.{end}", id())]);
    let (input, text) = ("16a48bd1-8ff3-41c6-8c77-fd1124d4aa7a", "[ASB Bridge peer message from fixture.]\nMade-up");
    let put = |id: &str| {
        fs::write(file("msg"), json!({ "id": id, "text": text }).to_string()).unwrap();
        asb_core::safe_file::set_mode(file("msg"), 0o600).unwrap();
    };
    let stop = || fixture.run("Stop", json!({}), 1).0;
    put(input);
    assert_eq!(stop(), json!({ "decision": "block", "reason": text }).to_string());
    assert_eq!(fs::read_to_string(file("taken")).unwrap(), input);
    // The guard of the first stop.
    assert_eq!([stop(), stop()], [NEUTRAL; 2]);
    for other in [&*id(), "not-a-uuid"] {
        let _ = fs::remove_file(file("taken"));
        put(other);
        assert_eq!(stop(), NEUTRAL);
        assert!(!fs::exists(file("taken")).unwrap());
    }
}

#[test]
fn a_windows_hook_record_has_the_process_of_mcode_no_kitty_fields_and_walks_again_only_when_needed() {
    let mut fixture = Fixture::new();
    for (name, value) in
        [("KITTY_WINDOW_ID", "7"), ("KITTY_PID", "3100"), ("KITTY_LISTEN_ON", "unix:/tmp/made-up.sock")]
    {
        fixture.env.insert(name.to_owned(), value.to_owned());
    }
    let no_read = |_: u32, _: &str| Err(no_process());
    let write = |event: &str, walk: &Walk, start_pid: u32, now_ms: i64, is_alive: &dyn Fn(u32) -> bool| {
        let run = |program: &str, args: &[&str], _: &RunOptions| walk.run(program, args);
        let tools = RecordTools {
            platform: Platform::Windows,
            start_pid: Some(start_pid),
            run: &run,
            is_alive,
            ..fixture.tools(&no_read, now_ms)
        };
        write_mcode_record(&lossless(&hook(event, json!({}))), &tools).unwrap().unwrap().to_value()
    };
    let first = Walk::new("4100 134085888000000001\r\n");
    let start = json!({ "conversationId": id(), "workspace": WORK, "state": "idle", "stateAtMs": 1000, "event": "SessionStart",
        "createdAtMs": 1000, "agyPid": 4100, "agyStartTicks": "134085888000000001" });
    assert_eq!(write("SessionStart", &first, 5200, 1000, &|_| true), start);
    assert!(first.scripts.lock().unwrap()[0].contains("$p = 5200\n"));
    // A later event of a live process keeps the PID without PowerShell.
    let none = Walk::new("");
    let later = write("UserPromptSubmit", &none, 5200, 2000, &|pid| pid == 4100);
    assert_eq!(
        json!([later["agyPid"], later["agyStartTicks"], later["createdAtMs"], later["state"]]),
        json!([4100, "134085888000000001", 1000, "working"])
    );
    assert!(none.scripts.lock().unwrap().is_empty());
    // The recorded process ended (a resume in a new mcode): the next event searches again.
    let moved = write("Stop", &Walk::new("4700 134085888000000999\r\n"), 5300, 3000, &|_| false);
    assert_eq!(json!([moved["agyPid"], moved["agyStartTicks"]]), json!([4700, "134085888000000999"]));
    assert_eq!(fixture.json(".json"), moved);
    // No mcode found: the record has no process fields.
    assert_eq!(write("SessionStart", &none, 5300, 4000, &|_| true).get("agyPid"), None);
}

#[test]
fn a_windows_record_has_the_time_of_the_event_and_not_of_its_process_lookup() {
    let fixture = Fixture::new();
    let started_ms = AtomicI64::new(0);
    let run = |_: &str, _: &[&str], _: &RunOptions| slow_lookup(&started_ms);
    let no_read = |_: u32, _: &str| Err(no_process());
    let tools = RecordTools { platform: Platform::Windows, run: &run, now_ms: None, ..fixture.tools(&no_read, 0) };
    let record = write_mcode_record(&lossless(&hook("SessionStart", json!({}))), &tools).unwrap().unwrap().to_value();
    assert!(record["stateAtMs"].as_i64().unwrap() <= started_ms.load(Relaxed), "{record}");
    assert_eq!(record["createdAtMs"], record["stateAtMs"]);
}
