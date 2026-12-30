//! The hooks as real programs with a made-up engine: `test/codex-wait.test.mjs`, the hook tests of `test/phone-approvals.test.mjs`, and the ones of
//! `test/asb-agy-hook.test.mjs` that start the client.

use asb_core::requests::MAX_DISPLAY_TEXT;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asb::hook::Reply;
use asb::hook_wait::{Provider, claude_approval, main_within};
use asb_core::folder::read_dir_sorted;
use asb_core::hook_install::agy::agy_hook_line;
use asb_core::hook_install::claude;
use asb_core::platform::Platform;
use asb_core::safe_file::{create_private_dir, write_atomic};
use serde_json::{Value, json};

const PROGRAM: &str = env!("CARGO_BIN_EXE_asb");
const SESSION: &str = "cccccccc-dddd-4eee-8fff-000000000007";
const REQUEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const ALLOW: &str = r#"{"behavior":"allow"}"#;

/// The method, the route, the token, and the body of each request.
type Requests = Arc<Mutex<Vec<Value>>>;
/// The status and the body of the answer to a request with this number, which starts at 1. `None` holds the request for 10 s.
type Answer = Box<dyn Fn(usize) -> Option<(u16, Value)> + Send>;

fn token() -> String {
    "a".repeat(64)
}

struct Home {
    temp: tempfile::TempDir,
    requests: Requests,
}

impl Home {
    /// A home with no engine.
    fn new() -> Self {
        Self { temp: tempfile::tempdir().unwrap(), requests: Requests::default() }
    }

    fn with_engine(answer: impl Fn(usize) -> Option<(u16, Value)> + Send + 'static) -> Self {
        let home = Self::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        home.write_runtime(listener.local_addr().unwrap().port());
        let requests = home.requests.clone();
        let answer: Answer = Box::new(answer);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                serve(stream.unwrap(), &requests, &answer);
            }
        });
        home
    }

    /// The engine opens a request and gives `end` to its poll.
    fn answered(end: Value) -> Self {
        Self::with_engine(move |count| {
            Some((200, if count == 1 { json!({ "wait": true, "requestId": REQUEST }) } else { end.clone() }))
        })
    }

    fn write_runtime(&self, port: u16) {
        let folder = self.temp.path().join("run/asb");
        create_private_dir(&folder).unwrap();
        let runtime = json!({ "schema": 1, "pid": std::process::id(), "port": port, "sourceToken": token() });
        write_atomic(folder.join("service.json"), runtime.to_string().as_bytes(), 0o600).unwrap();
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        let folder = |name: &str| self.temp.path().join(name);
        command.env_clear().env("PATH", "/usr/bin:/bin").env("HOME", self.temp.path());
        command.env("XDG_RUNTIME_DIR", folder("run")).env("XDG_STATE_HOME", folder("state"));
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    fn start(&self, args: &[&str]) -> (Child, ChildStdin) {
        let mut child = self.command(PROGRAM).arg("agent").args(args).spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        (child, stdin)
    }

    /// The exit code and the output of a client with this input. No client writes to stderr.
    fn run(&self, args: &[&str], input: &str) -> (Option<i32>, String) {
        let (child, mut stdin) = self.start(args);
        // The client can end before it read the whole input.
        let _ = stdin.write_all(input.as_bytes());
        drop(stdin);
        let end = end_of(child);
        if args.iter().any(|name| name.ends_with("-wait")) {
            // The texts of the request and of its answer stay in no file.
            let mut files = Vec::new();
            list_files(self.temp.path(), &mut files);
            assert!(files.iter().all(|file| file.ends_with("run/asb/service.json")), "{files:?}");
        }
        end
    }

    fn output(&self, client: &str, hook: &Value) -> String {
        let (code, output) = self.run(&[client], &hook.to_string());
        assert_eq!(code, Some(0));
        output
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

fn list_files(folder: &Path, files: &mut Vec<PathBuf>) {
    for name in read_dir_sorted(folder).unwrap() {
        let path = folder.join(name);
        if path.is_dir() { list_files(&path, files) } else { files.push(path) }
    }
}

fn end_of(child: Child) -> (Option<i32>, String) {
    let output = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    (output.status.code(), String::from_utf8(output.stdout).unwrap())
}

fn serve(mut stream: TcpStream, requests: &Requests, answer: &Answer) {
    let mut bytes = Vec::new();
    let mut chunk = [0; 64 * 1024];
    let (head, body) = loop {
        let size = stream.read(&mut chunk).unwrap();
        assert_ne!(size, 0);
        bytes.extend_from_slice(&chunk[..size]);
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
        let length = header(head, "content-length").map_or(0, |length| length.parse().unwrap());
        if body.len() >= length {
            break (head.to_owned(), body.to_owned());
        }
    };
    let line: Vec<_> = head.lines().next().unwrap().split(' ').collect();
    let body = if body.is_empty() { Value::Null } else { serde_json::from_str(&body).unwrap() };
    let count = {
        let mut requests = requests.lock().unwrap();
        requests.push(json!([line[0], line[1], header(&head, "x-asb-source-token"), body]));
        requests.len()
    };
    let Some((status, body)) = answer(count) else {
        // The client leaves a held request at its own limit.
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        assert_eq!(stream.read(&mut chunk).unwrap_or_default(), 0);
        return;
    };
    let body = body.to_string();
    let _ = write!(stream, "HTTP/1.1 {status} OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    let line = head.lines().find(|line| line.to_ascii_lowercase().starts_with(&format!("{name}:")))?;
    Some(line[name.len() + 1..].trim())
}

/// `{"hookSpecificOutput":…}` with this decision, as text, because the order of the keys counts.
fn decision(decision: &str) -> String {
    format!("{{\"hookSpecificOutput\":{{\"hookEventName\":\"PermissionRequest\",\"decision\":{decision}}}}}\n")
}

fn deny(message: &str) -> String {
    decision(&format!(r#"{{"behavior":"deny","message":"{message}"}}"#))
}

fn codex_input() -> Value {
    json!({ "hook_event_name": "PermissionRequest", "session_id": "codex-test-thread", "tool_name": "Bash", "cwd": "/made-up/folder name",
        "tool_input": { "command": "printf \"two words\\n\"\ntrue", "marker": "not sent" } })
}

/// The Codex input with one other field.
fn codex_with(key: &str, value: Value) -> Value {
    let mut input = codex_input();
    input[key] = value;
    input
}

/// A PermissionRequest of Claude Code.
fn permission(tool: &str, input: Value) -> Value {
    json!({ "session_id": SESSION, "transcript_path": "/work/none.jsonl", "cwd": "/work", "prompt_id": "p-1", "permission_mode": "default",
        "hook_event_name": "PermissionRequest", "tool_name": tool, "tool_input": input })
}

/// An end with other fields of the engine, which change nothing.
fn with_extra_fields(decision: &str) -> Value {
    json!({ "state": "answered", "decision": decision, "mode": "acceptEdits", "updatedInput": { "plan": "other" }, "interrupt": true,
        "updatedPermissions": [{ "type": "setMode", "mode": "plan", "destination": "userSettings" }] })
}

/// The two requests of a client whose request the engine opened.
fn wait_requests(body: Value) -> Vec<Value> {
    vec![
        json!(["POST", "/api/agent/wait", token(), body]),
        json!(["POST", format!("/api/agent/wait/{REQUEST}"), token(), null]),
    ]
}

#[test]
fn codex_decisions_have_the_exact_output_and_only_the_approval_fields_go_to_the_engine() {
    let input = codex_input();
    let shown = |label: &str, text: &Value| json!({ "label": label, "text": text, "mono": true });
    let display = [shown("Command", &input["tool_input"]["command"]), shown("Folder", &input["cwd"])];
    let approval = json!({ "kind": "tool", "title": "Allow a shell command?", "note": true, "display": display });
    let body = json!({ "provider": "codex", "sessionKey": input["session_id"], "approval": approval, "closeBeforeCodexHookEnds": true });
    for (end, expected) in [
        (json!({ "state": "answered", "decision": "allow" }), decision(ALLOW)),
        (json!({ "state": "answered", "decision": "allow_always" }), decision(ALLOW)),
        (json!({ "state": "answered", "decision": "deny" }), deny("Denied.")),
        (
            json!({ "state": "answered", "decision": "deny", "note": "Use a different folder." }),
            deny("Use a different folder."),
        ),
    ] {
        let home = Home::answered(end);
        assert_eq!(home.output("codex-wait", &input), expected);
        assert_eq!(home.requests(), wait_requests(body.clone()));
    }
}

#[test]
fn codex_accepts_non_bash_tools_and_sanitizes_long_or_hidden_inputs() {
    let read = json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "codex-test-thread",
        "tool_name": "Read",
        "cwd": "/work/\u{1b}demo",
        "tool_input": { "path": "/work/a.txt", "limit": 20 }
    });
    let home = Home::answered(json!({ "state": "answered", "decision": "allow" }));
    assert_eq!(home.output("codex-wait", &read), decision(ALLOW));
    let expected_read = json!({
        "provider": "codex",
        "sessionKey": "codex-test-thread",
        "approval": {
            "kind": "tool",
            "title": "Allow Read?",
            "display": [
                { "label": "Folder", "text": "/work/demo", "mono": true },
                { "label": "Input", "text": "path, limit", "mono": false }
            ],
            "note": true
        },
        "closeBeforeCodexHookEnds": true
    });
    assert_eq!(home.requests(), wait_requests(expected_read));

    let long_bash = json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "codex-test-thread",
        "tool_name": "Bash",
        "cwd": false,
        "tool_input": { "command": format!("safe\u{202e}{}", "x".repeat(MAX_DISPLAY_TEXT)) }
    });
    let home = Home::answered(json!({ "state": "answered", "decision": "deny" }));
    assert_eq!(home.output("codex-wait", &long_bash), deny("Denied."));
    let expected_bash = json!({
        "provider": "codex",
        "sessionKey": "codex-test-thread",
        "approval": {
            "kind": "tool",
            "title": "Allow a shell command?",
            "display": [{ "label": "Command", "text": format!("safe{}…", "x".repeat(15_995)), "mono": true }],
            "note": true
        },
        "closeBeforeCodexHookEnds": true
    });
    assert_eq!(home.requests(), wait_requests(expected_bash));
}

#[test]
fn a_wait_that_is_false_closed_refused_or_invalid_and_no_engine_end_the_hook_with_no_output() {
    let open = || json!({ "wait": true, "requestId": REQUEST });
    let question = json!({ "questions": [{ "question": "Pick one?", "options": [{ "label": "A" }] }] });
    for (client, input) in [
        ("codex-wait", codex_input()),
        ("claude-wait", permission("Bash", json!({ "command": "ls" }))),
        ("claude-wait", permission("AskUserQuestion", question)),
    ] {
        for (opened, polled, count) in [
            ((200, json!({ "wait": false })), json!(null), 1),
            ((200, open()), json!({ "state": "closed" }), 2),
            ((200, json!({ "wait": true, "requestId": "bad" })), json!(null), 1),
            ((200, open()), json!({ "state": "answered", "decision": "unknown" }), 2),
            ((200, open()), json!({ "state": "answered", "answers": { "q": "A" } }), 2),
            ((400, json!({ "error": "Invalid approval." })), json!(null), 1),
            ((500, json!({ "error": "x" })), json!(null), 1),
            // The engine started again and does not know the request.
            ((200, open()), json!({ "error": "Unknown question." }), 2),
        ] {
            // For a question this is a good end.
            if input["tool_name"] == "AskUserQuestion" && polled.get("answers").is_some() {
                continue;
            }
            let status = if polled.get("error").is_some() { 404 } else { 200 };
            let home = Home::with_engine(move |count| {
                Some(if count == 1 { opened.clone() } else { (status, polled.clone()) })
            });
            assert_eq!(home.output(client, &input), "");
            assert_eq!(home.requests().len(), count);
        }
        assert_eq!(Home::new().output(client, &input), "");
        // The port of an engine that ended.
        let home = Home::new();
        home.write_runtime(TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port());
        assert_eq!(home.output(client, &input), "");
    }
}

#[test]
fn an_input_that_the_phone_cannot_show_whole_and_bad_input_send_no_request() {
    let home = Home::with_engine(|_| Some((200, json!({ "wait": true, "requestId": REQUEST }))));
    let long = |count: usize| "x".repeat(count);
    let codex = [
        codex_with("hook_event_name", json!("PreToolUse")),
        codex_with("session_id", json!("")),
        codex_with("session_id", json!(42)),
        codex_with("tool_name", json!("")),
        codex_with("tool_name", json!("Bad\u{202e}Tool")),
        codex_with("tool_name", json!("a\nb")),
        codex_with("tool_input", json!({ "command": "" })),
        codex_with("tool_input", json!({ "command": "\u{202e}" })),
        codex_with("pad", json!(" ".repeat(256 * 1024))),
    ];
    let mut subagent_plan = permission("ExitPlanMode", json!({ "plan": "Synthetic plan" }));
    subagent_plan["agent_id"] = json!("a-1");
    let mut other_event = permission("Bash", json!({ "command": "ls" }));
    other_event["hook_event_name"] = json!("PreToolUse");
    let mut no_session = permission("Bash", json!({ "command": "ls" }));
    no_session["session_id"] = json!("");
    let claude = [
        subagent_plan,
        other_event,
        no_session,
        permission("Bash", json!({ "command": "" })),
        permission("Bash", json!({ "command": "\u{1b}\u{202e}" })),
        permission("Write", json!({ "file_path": "", "content": "" })),
        permission("Edit", json!({ "file_path": "\u{1b}" })),
        permission("NotebookEdit", json!({ "notebook_path": "\u{7}" })),
        permission("WebFetch", json!({ "url": "\u{202e}", "prompt": "x" })),
        permission("Synthetic\u{202e}Tool", json!({})),
        permission("ExitPlanMode", json!({ "plan": "\u{200b}" })),
        permission("ExitPlanMode", json!({ "plan": 5 })),
        permission("ExitPlanMode", json!({ "plan": ["Synthetic plan"] })),
        permission("ExitPlanMode", json!({ "plan": "" })),
        permission("ExitPlanMode", json!({ "planFilePath": "/p.md" })),
        permission("AskUserQuestion", json!("x")),
    ];
    for (client, inputs) in [("codex-wait", &codex[..]), ("claude-wait", &claude[..])] {
        for input in inputs {
            assert_eq!(home.output(client, input), "", "{client} {input:.200}");
        }
        for input in ["null", "{", "{bad", "[]", &long(256 * 1024 + 1)] {
            assert_eq!(home.run(&[client], input), (Some(0), String::new()), "{client} {input:.20}");
        }
    }
    assert_eq!(home.requests(), Vec::<Value>::new());
}

/// The client of the next test, in its own process, because its limit ends it.
#[test]
#[ignore = "only as a program of the next test"]
fn deadline_client() {
    std::process::exit(main_within(Provider::Codex, Some(Duration::from_millis(1_200))));
}

#[test]
fn one_total_deadline_cuts_a_held_poll_short_with_no_decision() {
    let home = Home::with_engine(|count| match count {
        1 => Some((200, json!({ "wait": true, "requestId": REQUEST }))),
        2 => {
            std::thread::sleep(Duration::from_millis(400));
            Some((200, json!({ "state": "open" })))
        }
        _ => None,
    });
    let mut command = home.command(std::env::current_exe().unwrap());
    command.args(["--exact", "programs::deadline_client", "--ignored", "--nocapture"]);
    let started = Instant::now();
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(codex_input().to_string().as_bytes()).unwrap();
    let (code, output) = end_of(child);
    assert_eq!(code, Some(0));
    assert!(!output.contains("hookSpecificOutput"), "{output}");
    assert!(started.elapsed() < Duration::from_secs(9));
    let routes: Vec<_> = home.requests().iter().map(|request| request[1].clone()).collect();
    let poll = format!("/api/agent/wait/{REQUEST}");
    assert_eq!(routes, ["/api/agent/wait", &poll, &poll]);
}

#[test]
fn a_claude_question_goes_to_the_same_route_and_its_answers_come_back_with_the_questions() {
    let one = r#"[{"question":"Which item?","header":"Item","options":[{"label":"One","description":"First item"}],"multiSelect":false}]"#;
    // The questions go back unchanged, with their unknown keys.
    let two = r#"[{"question":"Colors?","options":[{"label":"A"},{"label":"B"}],"multiSelect":true,"extra":[12345678901234567890,"kept"]},{"question":"Size?","options":[{"label":"Large"}]}]"#;
    for (questions, answers) in
        [(one, r#"{"Which item?":"One"}"#), (two, r#"{"Colors?":"A, B","Size?":"Large, typed"}"#)]
    {
        let end = json!({ "state": "answered", "answers": serde_json::from_str::<Value>(answers).unwrap() });
        let home = Home::with_engine(move |count| {
            Some(match count {
                // A slow first reply is inside the limit of 2 s.
                1 => {
                    std::thread::sleep(Duration::from_secs(1));
                    (200, json!({ "wait": true, "requestId": REQUEST }))
                }
                2 => (200, json!({ "state": "open" })),
                _ => (200, end.clone()),
            })
        });
        // As text: the order of the keys counts.
        let input = permission("AskUserQuestion", json!("<input>")).to_string();
        let input = input.replace("\"<input>\"", &format!(r#"{{"questions":{questions}}}"#));
        let expected =
            format!(r#"{{"behavior":"allow","updatedInput":{{"questions":{questions},"answers":{answers}}}}}"#);
        assert_eq!(home.run(&["claude-wait"], &input), (Some(0), decision(&expected)));
        let questions: Value = serde_json::from_str(questions).unwrap();
        let body = json!({ "provider": "claude", "sessionKey": SESSION, "question": { "questions": questions } });
        let mut requests = wait_requests(body);
        requests.push(requests[1].clone());
        assert_eq!(home.requests(), requests);
    }
}

#[test]
fn the_claude_hook_prints_the_exact_allow_and_deny_decisions_of_the_phone() {
    let bash = permission("Bash", json!({ "command": "echo synthetic", "description": "Say it" }));
    let home = Home::answered(json!({ "state": "answered", "decision": "allow" }));
    assert_eq!(home.output("claude-wait", &bash), decision(ALLOW));
    let approval = claude_approval(&bash).unwrap();
    let body = json!({ "provider": "claude", "sessionKey": SESSION, "approval": approval });
    assert_eq!(home.requests(), wait_requests(body));
    for (end, expected) in [
        (json!({ "state": "answered", "decision": "deny" }), deny("Denied.")),
        (
            json!({ "state": "answered", "decision": "deny", "note": "Use the test folder" }),
            deny("Use the test folder"),
        ),
        (with_extra_fields("allow"), decision(ALLOW)),
        (with_extra_fields("deny"), deny("Denied.")),
        (json!({ "state": "answered", "decision": "maybe" }), String::new()),
    ] {
        assert_eq!(Home::answered(end).output("claude-wait", &bash), expected);
    }
}

#[test]
fn half_an_emoji_in_the_input_of_a_hook_does_not_lose_the_request() {
    let home = Home::answered(json!({ "state": "answered", "decision": "allow" }));
    let hook = permission("Bash", json!({ "command": "<command>" })).to_string();
    let hook = hook.replace("<command>", r"echo \ud83d");
    assert_eq!(home.run(&["claude-wait"], &hook), (Some(0), decision(ALLOW)));
    assert_eq!(home.requests()[0][3]["approval"]["display"][0]["text"], "echo \u{fffd}");
}

#[test]
fn claude_allow_always_returns_updated_permissions_when_suggestions_exist() {
    let suggestions = r#"[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"echo *"}],"behavior":"allow","destination":"session","extra":12345678901234567890}]"#;
    let mut bash = permission("Bash", json!({ "command": "echo synthetic" }));
    bash["permission_suggestions"] = serde_json::from_str(suggestions).unwrap();

    let always = Home::answered(json!({ "state": "answered", "decision": "allow_always" }));
    let expected_always = format!(r#"{{"behavior":"allow","updatedPermissions":{suggestions}}}"#);
    assert_eq!(always.output("claude-wait", &bash), decision(&expected_always));
    assert_eq!(always.requests()[0][3]["approval"]["allowAlwaysLabel"], "Always allow");

    let once = Home::answered(json!({ "state": "answered", "decision": "allow" }));
    assert_eq!(once.output("claude-wait", &bash), decision(ALLOW));

    let plain = permission("Bash", json!({ "command": "echo synthetic" }));
    let no_suggestions = Home::answered(json!({ "state": "answered", "decision": "allow_always" }));
    assert_eq!(no_suggestions.output("claude-wait", &plain), decision(ALLOW));
    assert_eq!(no_suggestions.requests()[0][3]["approval"].get("allowAlwaysLabel"), None);
}

#[test]
fn a_plan_allow_gives_the_unchanged_input_and_the_bypass_mode_and_a_plan_deny_keeps_planning() {
    let plan = "Synthetic plan\nwith two lines";
    let input = r#"{"plan":"Synthetic plan\nwith two lines","planFilePath":"/work/plans/p.md","syntheticUnknown":{"nested":[1,12345678901234567890,null]},"flag":false}"#;
    // As text: the order of the input stays.
    let hook = permission("ExitPlanMode", json!("<input>")).to_string().replace("\"<input>\"", input);
    let allow = json!({ "state": "answered", "decision": "allow" });
    let home = Home::answered(allow);
    let mode = r#"[{"type":"setMode","mode":"bypassPermissions","destination":"session"}]"#;
    let expected = format!(r#"{{"behavior":"allow","updatedInput":{input},"updatedPermissions":{mode}}}"#);
    assert_eq!(home.run(&["claude-wait"], &hook), (Some(0), decision(&expected)));
    // The registration has no file path.
    let after = json!({ "label": "After approval", "text": "Bypass permissions mode, if this session allows it", "mono": false });
    let display = json!([{ "label": "Plan", "text": plan, "mono": false }, after]);
    let approval = json!({ "kind": "plan", "title": "Approve this plan?", "display": display, "note": true });
    let body = json!({ "provider": "claude", "sessionKey": SESSION, "approval": approval });
    assert_eq!(home.requests(), wait_requests(body));
    let same = Home::answered(with_extra_fields("allow"));
    assert_eq!(same.run(&["claude-wait"], &hook), (Some(0), decision(&expected)));
    for (end, message) in [
        (json!({ "state": "answered", "decision": "deny" }), Some("Keep planning.")),
        (with_extra_fields("deny"), Some("Keep planning.")),
        (
            json!({ "state": "answered", "decision": "deny", "note": "Synthetic note." }),
            Some("Keep planning: Synthetic note."),
        ),
        (json!({ "state": "answered", "decision": "maybe" }), None),
    ] {
        let expected = message.map(deny).unwrap_or_default();
        assert_eq!(Home::answered(end).run(&["claude-wait"], &hook), (Some(0), expected));
    }
    // A plan of 16,000 characters goes to the phone.
    let longest = Home::answered(json!({ "state": "answered", "decision": "deny" }));
    longest.output("claude-wait", &permission("ExitPlanMode", json!({ "plan": "p".repeat(MAX_DISPLAY_TEXT) })));
    let text = longest.requests()[0][3]["approval"]["display"][0]["text"].clone();
    assert_eq!(text.as_str().unwrap().len(), MAX_DISPLAY_TEXT);
}

#[test]
fn the_written_claude_command_runs_the_launcher_and_ends_with_code_0_for_bad_input() {
    let home = Home::new();
    let command = claude::HOOK.hook_command(PROGRAM, Platform::Linux);
    let mut child = home.command("/bin/sh").args(["-c", &command]).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"not json {").unwrap();
    assert_eq!(end_of(child), (Some(0), String::new()));
}

const AGY: &str = "9d482c79-a221-41ba-96c9-1c571ac0565b";

#[test]
fn the_agy_clients_give_their_reply_with_code_0_and_write_their_files() {
    let home = Home::new();
    let reply = |text: &str| (Some(0), text.to_owned());
    assert_eq!(home.run(&["agy-hook", "PreToolUse"], "not json"), reply("{\"decision\":\"ask\"}\n"));
    let hook = json!({ "hookEventName": "PreInvocation", "conversationId": AGY, "workspacePaths": ["/work/demo"] });
    assert_eq!(home.run(&["agy-hook", "PreInvocation"], &hook.to_string()), reply("{}\n"));
    let file = |end: &str| home.temp.path().join(format!("state/asb/agy/{AGY}.{end}"));
    let record: Value = serde_json::from_str(&fs::read_to_string(file("json")).unwrap()).unwrap();
    let expected_pid =
        asb_core::focus::agy_process(std::process::id(), |pid, name| fs::read_to_string(format!("/proc/{pid}/{name}")))
            .map(|process| json!(process.pid));
    assert_eq!((record["state"].as_str(), record.get("agyPid").cloned()), (Some("working"), expected_pid));
    let title = json!({ "conversation_id": AGY, "conversation_title": "cli-renamed", "workspace": "/work/demo" });
    assert_eq!(home.run(&["agy-title"], &title.to_string()), reply("cli-renamed"));
    assert_eq!(fs::read_to_string(file("title")).unwrap(), "cli-renamed");
}

#[cfg(target_os = "linux")]
#[test]
fn the_real_client_under_the_installed_line_writes_one_record_and_prints_its_reply_once() {
    let home = Home::new();
    let tool = json!({ "id": "call-1", "name": "ask_question", "args": {} });
    for (event, reply, tool) in [("PreInvocation", "{}", Value::Null), ("PreToolUse", "{\"decision\":\"ask\"}", tool)] {
        let mut child =
            home.command("/bin/sh").args(["-c", &agy_hook_line(PROGRAM, event, Platform::Linux)]).spawn().unwrap();
        let input = json!({ "hookEventName": event, "conversationId": AGY, "workspacePaths": ["/work/demo"], "lastUserInput": "made-up",
            "toolCall": tool });
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        assert_eq!(end_of(child), (Some(0), reply.to_owned()));
    }
    let records = home.temp.path().join("state/asb/agy");
    let name = format!("{AGY}.json");
    assert_eq!(read_dir_sorted(&records).unwrap(), [&*name]);
    assert!(fs::read_to_string(records.join(name)).unwrap().contains("\"state\":\"question\""));
}

/// The client of the next test, in its own process, because a panic ends it.
#[test]
#[ignore = "only as a program of the next test"]
fn panic_client() {
    let reply = Arc::new(Reply::new(|text| asb_core::program::write_stdout(&format!("<{text}>"))));
    reply.give_for_panics("neutral");
    let _ = std::thread::spawn(|| panic!("made-up")).join();
}

#[test]
fn a_panic_gives_the_neutral_reply_and_code_0_and_prints_nothing_else() {
    let mut command = Home::new().command(std::env::current_exe().unwrap());
    command.args(["--exact", "programs::panic_client", "--ignored", "--nocapture"]);
    let (code, output) = end_of(command.spawn().unwrap());
    assert_eq!((code, output.matches("<neutral>").count()), (Some(0), 1), "{output}");
}

#[test]
fn an_agy_client_whose_stdin_never_closes_ends_at_3_s_with_its_one_neutral_reply() {
    let homes = [Home::new(), Home::new(), Home::new()];
    let calls = [
        (&["agy-hook", "PreToolUse"][..], "{\"decision\":\"ask\"}\n"),
        (&["agy-hook", "Stop"][..], "{}\n"),
        (&["agy-title"][..], "agy"),
    ];
    let started = Instant::now();
    let clients: Vec<_> = homes
        .iter()
        .zip(calls)
        .map(|(home, (args, reply))| {
            let (child, mut stdin) = home.start(args);
            stdin.write_all(b"{\"made-up\":").unwrap();
            (child, stdin, reply)
        })
        .collect();
    for (child, stdin, reply) in clients {
        assert_eq!(end_of(child), (Some(0), reply.to_owned()));
        assert!(started.elapsed() >= Duration::from_millis(2_900));
        drop(stdin);
    }
    assert!(started.elapsed() < Duration::from_millis(4_500), "{:?}", started.elapsed());
}
