//! `asb agent agy-hook <event>` and `asb agent agy-title`: the hook client and the window title of the Antigravity CLI (agy).
//! The hook keeps one record per conversation with session metadata and state, never prompt, answer, tool input, or
//! error text. Stop can read its local mailbox. Only `PreToolUse` of `ask_question`, `run_command`, `edit_file`, or `write_file` contacts the local
//! engine, so that a paired phone can answer or approve.

use std::fs;
use std::io::{self, Read as _};
use std::sync::Arc;
use std::time::Duration;

use asb_core::agy::mailbox::{StopHook, take_agy_mailbox};
use asb_core::agy::records::{
    agy_absolute_path, agy_parent_id, agy_transcript_path, read_agy_title, valid_agy_agent_name, valid_agy_title,
};
use asb_core::focus::{
    MAX_LISTEN_ON, ProcessIdentity, agy_process, agy_windows_process, is_digits, is_kitty_listen_on,
};
use asb_core::folder::read_dir_sorted;
use asb_core::hook_install::agy::neutral_reply;
use asb_core::js;
use asb_core::path;
use asb_core::platform::{Platform, current_env, env_text, home_dir};
use asb_core::platform_paths::records_dir;
use asb_core::program;
use asb_core::references::is_uuid;
use asb_core::runtime_text::uninterrupted;
use asb_core::safe_file::{create_private_dir, open_no_follow};
use serde_json::{Value, json};

use crate::hook::{
    MAX_INPUT, MAX_SHOWN, RecordTools, Reply, end_after, is_small_file, item, object_of, open_request, present,
    read_input, shown, write_record,
};

const MAX_TITLE_INPUT: usize = 64 * 1024;
const MAX_RECORD: u64 = 16 * 1024;
/// agy waits for the hook, so it ends at this time, whatever it does.
const LIMIT: Duration = Duration::from_secs(3);
const QUESTION_TOOL: &str = "ask_question";

/// The next state of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NextState {
    pub state: &'static str,
    /// The turn ended, but work of it goes on.
    pub is_background: bool,
}

/// `None` when the event changes nothing.
pub fn agy_next_state(hook: &Value) -> Option<NextState> {
    let is_question = || hook["toolCall"]["name"] == QUESTION_TOOL;
    let state = match hook["hookEventName"].as_str()? {
        "SessionStart" => "idle",
        "PreInvocation" => "working",
        "PreToolUse" if is_question() => "question",
        "PostToolUse" if is_question() => "working",
        "Stop" => match (hook["error"].as_str(), hook["fullyIdle"].as_bool()) {
            (Some(error), _) if !error.is_empty() => "failed",
            (_, Some(true)) => "done",
            (_, Some(false)) => return Some(NextState { state: "working", is_background: true }),
            _ => return None,
        },
        _ => return None,
    };
    Some(NextState { state, is_background: false })
}

/// The fields of a record that the next one keeps.
struct OldRecord {
    created_at_ms: f64,
    value: Value,
}

fn old_record(file: &str, platform: Platform) -> Option<OldRecord> {
    if platform.is_windows() && !is_small_file(&uninterrupted(|| fs::symlink_metadata(file)).ok()?, MAX_RECORD) {
        return None;
    }
    let mut handle = open_no_follow(file, platform).ok()?;
    if !is_small_file(&uninterrupted(|| handle.metadata()).ok()?, MAX_RECORD) {
        return None;
    }
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes).ok()?;
    let value = js::parse(&String::from_utf8_lossy(&bytes)).ok().filter(|value| !value.is_null())?;
    let created_at_ms = js::number_of(&value["createdAtMs"]);
    let created_at_ms = if created_at_ms.is_finite() && created_at_ms > 0.0 { created_at_ms } else { 0.0 };
    Some(OldRecord { created_at_ms, value })
}

impl OldRecord {
    fn is_of(&self, agy: &ProcessIdentity) -> bool {
        self.value["agyPid"] == agy.pid && self.value["agyStartTicks"] == *agy.start_ticks
    }
}

/// agy hooks carry no parent ID. A subagent runs in the agy process of its parent and starts while that parent works, so a new conversation's parent
/// is the one working root conversation of the same agy process.
fn agy_process_parent(dir: &str, id: &str, agy: &ProcessIdentity, platform: Platform) -> Option<String> {
    let names = read_dir_sorted(dir).ok()?;
    let others =
        names.iter().filter_map(|name| name.strip_suffix(".json")).filter(|other| is_uuid(other) && *other != id);
    let mut found = others.filter(|other| {
        old_record(&path::join(&[dir, &format!("{other}.json")]), platform).is_some_and(|record| {
            record.value["state"] == "working"
                && !js::truthy(&record.value["parentConversationId"])
                && record.is_of(agy)
        })
    });
    let parent = found.next()?;
    found.next().is_none().then(|| parent.to_owned())
}

/// The conversation ID in lower case.
fn conversation_id(hook: &Value) -> Option<String> {
    hook["conversationId"].as_str().filter(|id| is_uuid(id)).map(str::to_lowercase)
}

fn absolute_path(value: &Value) -> Option<String> {
    Some(agy_absolute_path(value.as_str()?)).filter(|path| !path.is_empty())
}

/// Writes the record of the conversation and gives it; `None` for an event that has none.
pub fn write_agy_record(hook: &Value, tools: &RecordTools) -> io::Result<Option<Value>> {
    // The time of the event: the lookup of the agent can need seconds on Windows.
    let now_ms = tools.now_ms();
    let (home, platform) = (tools.home()?, tools.platform);
    let (Some(next), Some(id)) = (agy_next_state(hook), conversation_id(hook)) else { return Ok(None) };
    let Some(workspace) = absolute_path(&hook["workspacePaths"][0]).or_else(|| absolute_path(&hook["cwd"])) else {
        return Ok(None);
    };
    let dir = tools.dir.map_or_else(|| records_dir("agy", tools.env, home, platform), str::to_owned);
    let file = path::join(&[&dir, &format!("{id}.json")]);
    let mut agy = if platform.is_windows() { None } else { agy_process(tools.parent_pid(), tools.read) };
    let transcript = hook["transcriptPath"].as_str().map(|path| agy_transcript_path(path, home));
    create_private_dir(&dir)?;
    let previous = old_record(&file, platform);
    let old = |key: &str| previous.as_ref().and_then(|record| record.value.get(key));
    // A Windows lookup starts PowerShell.
    let keeps_old_process =
        platform.is_windows() && hook["hookEventName"] != "SessionStart" && old("agyPid").is_some_and(js::truthy);
    if platform.is_windows() && !keeps_old_process {
        agy = agy_windows_process(tools.parent_pid(), tools.run);
    }
    let named_parent = hook.get("parentConversationId").or_else(|| old("parentConversationId"));
    let parent = named_parent.and_then(Value::as_str).and_then(|parent| agy_parent_id(parent, &id));
    let parent = parent.or_else(|| match (&previous, &agy) {
        (None, Some(agy)) => {
            agy_process_parent(&dir, &id, agy, platform).and_then(|parent| agy_parent_id(&parent, &id))
        }
        _ => None,
    });
    let agent_name =
        hook["agentName"].as_str().map(js::trim).filter(|name| parent.is_some() && valid_agy_agent_name(name));
    let created_at_ms = previous.as_ref().map(|record| record.created_at_ms).filter(|time| *time > 0.0);
    let kitty = |name| Some(env_text(tools.env, name)).filter(|value| is_digits(value, 10));
    let listen_on = Some(env_text(tools.env, "KITTY_LISTEN_ON"))
        .filter(|value| js::utf16_len(value) <= MAX_LISTEN_ON && is_kitty_listen_on(value));
    let text = |value: Option<&str>| value.map(Value::from);
    let (pid, ticks) = if keeps_old_process {
        (old("agyPid").cloned(), old("agyStartTicks").cloned())
    } else {
        let pid = agy.as_ref().map(|agy| agy.pid.into());
        (pid, text(agy.as_ref().map(|agy| &*agy.start_ticks)))
    };
    let fields = [
        ("conversationId", text(Some(&id))),
        ("workspace", text(Some(&workspace))),
        ("state", text(Some(next.state))),
        ("stateAtMs", Some(now_ms.into())),
        ("event", hook.get("hookEventName").cloned()),
        ("createdAtMs", Some(created_at_ms.map_or_else(|| now_ms.into(), js::number))),
        ("parentConversationId", text(parent.as_deref())),
        ("agentName", text(agent_name)),
        ("agyPid", pid),
        ("agyStartTicks", ticks),
        ("kittyWindowId", text(kitty("KITTY_WINDOW_ID"))),
        ("kittyPid", text(kitty("KITTY_PID"))),
        ("kittyListenOn", text(listen_on)),
        ("background", next.is_background.then_some(true.into())),
        ("transcriptMtimePath", text(transcript.as_deref().filter(|path| !path.is_empty()))),
    ];
    let record = present(fields);
    write_record(&file, js::stringify(&record).as_bytes())?;
    Ok(Some(record))
}

/// The body of `POST /api/agent/wait`.
fn request_body(hook: &Value, kind: &str, value: Value) -> Option<Value> {
    Some(json!({ "provider": "antigravity", "sessionKey": conversation_id(hook)?, kind: value }))
}

fn question_body(hook: &Value) -> Option<Value> {
    let option = |label: &Value| label.is_string().then(|| json!({ "label": label }));
    let question = |item: &Value| {
        Some(json!({
            "question": item["question"].as_str()?,
            "options": item["options"].as_array()?.iter().map(option).collect::<Option<Vec<_>>>()?,
            "multiSelect": item["is_multi_select"] == true
        }))
    };
    let items = hook["toolCall"]["args"]["questions"].as_array().filter(|items| !items.is_empty())?;
    let questions: Vec<_> = items.iter().map(question).collect::<Option<_>>()?;
    request_body(hook, "question", json!({ "questions": questions }))
}

/// Never the content of a file or of an edit.
fn approval_body(hook: &Value, tool: &str) -> Option<Value> {
    let args = &hook["toolCall"]["args"];
    let argument = |label: &str, key: &str| {
        let clean = shown(args[key].as_str()?, MAX_SHOWN);
        (!clean.is_empty()).then(|| item(label, &clean, true))
    };
    let (title, mut display) = match tool {
        "run_command" => ("Allow a shell command?", vec![argument("Command", "CommandLine")?]),
        "write_file" => ("Allow a new file?", vec![argument("File", "Path")?]),
        "edit_file" => ("Allow a file edit?", vec![argument("File", "Path")?]),
        _ => return None,
    };
    if tool == "write_file" {
        let size = args["Content"].as_str().map_or(0, js::utf16_len);
        display.push(item("Size", &format!("{size} characters"), false));
    }
    let approval = json!({ "kind": "tool", "title": title, "display": display, "note": false,
        "allowAlwaysLabel": "Always allow" });
    request_body(hook, "approval", approval)
}

/// The run of the hook after its first reply. An error ends it: the reply of a Stop then changes nothing. `write` and `post` are for tests.
pub fn agy_hook(
    event: &str,
    input: impl FnOnce(usize) -> io::Result<Option<String>>,
    reply: &Reply,
    tools: &RecordTools,
    write: impl FnOnce(&Value, &RecordTools) -> io::Result<Option<Value>>,
    post: impl FnOnce(Value),
) {
    let is_unix = !tools.platform.is_windows();
    // The other hooks reply before they read stdin. Stop waits to see if it can continue the session.
    if event != "Stop" || !is_unix {
        reply.give(neutral_reply(event));
    }
    let run = || -> io::Result<()> {
        let Some(text) = input(MAX_INPUT)? else { return Ok(()) };
        let Some(hook) = object_of(&text)?.filter(|hook| hook["hookEventName"] == event) else {
            return Ok(());
        };
        write(&hook, tools)?;
        if !is_unix {
            return Ok(());
        }
        if event == "PreToolUse" {
            let body = hook["toolCall"]["name"].as_str().and_then(|tool| match tool {
                QUESTION_TOOL => question_body(&hook),
                tool => approval_body(&hook, tool),
            });
            if let Some(body) = body {
                post(body);
            }
        }
        if event == "Stop" {
            let id = hook["conversationId"].as_str().unwrap_or_default();
            let continuation_active = hook["continuationActive"] == true;
            if let Some(text) = take_agy_mailbox(&StopHook { conversation_id: id, continuation_active }, tools.env)? {
                let answer = json!({ "decision": "continue", "reason": text.to_string_lossy() });
                reply.give(&js::stringify(&answer));
            }
        }
        Ok(())
    };
    let _ = run();
    reply.give(neutral_reply(event));
}

/// `asb agent agy-hook <event>`: `args` starts with the event. It gives the exit code.
pub fn main(args: &[String]) -> i32 {
    let event = args.first().map_or("", String::as_str);
    let neutral = neutral_reply(event);
    let reply = Arc::new(Reply::new(|text| program::write_stdout(&format!("{text}\n"))));
    let _limit = start_limit(&reply, neutral);
    let (env, home) = (current_env(), home_dir().ok());
    let tools = RecordTools::system(&env, home.as_deref());
    let post = |body| {
        if let Some(home) = &home {
            open_request(&env, tools.platform, home, body);
        }
    };
    agy_hook(event, read_input, &reply, &tools, write_agy_record, post);
    0
}

/// At the limit, or for a panic, the program gives `text`, if it gave nothing before, and ends.
fn start_limit(reply: &Arc<Reply>, text: &'static str) -> std::sync::mpsc::Sender<()> {
    reply.give_for_panics(text);
    let reply = reply.clone();
    end_after(LIMIT, move || {
        reply.give(text);
        program::exit(0);
    })
}

const NO_TITLE: &str = "agy";

/// `asb agent agy-title`: the window title command of agy. It reads only `conversation_id`, `conversation_title`, `workspace`, and `cwd`, saves a
/// valid title to `<id>.title` when it changed, and prints the window title with no newline.
pub fn title_main() -> i32 {
    let env = current_env();
    let home = match home_dir() {
        Ok(home) => home,
        Err(error) => program::uncaught(program::Origin::Exception, "Error", &error.to_string()),
    };
    let reply = Arc::new(Reply::new(program::write_stdout));
    let _limit = start_limit(&reply, NO_TITLE);
    agy_title(read_input, &reply, &RecordTools::system(&env, Some(&home)));
    0
}

pub fn agy_title(input: impl FnOnce(usize) -> io::Result<Option<String>>, reply: &Reply, tools: &RecordTools) {
    let mut label = NO_TITLE.to_owned();
    let _ = title_run(input, reply, tools, &mut label);
    reply.give(&label);
}

fn title_run(
    input: impl FnOnce(usize) -> io::Result<Option<String>>,
    reply: &Reply,
    tools: &RecordTools,
    label: &mut String,
) -> io::Result<()> {
    let (home, platform) = (tools.home()?, tools.platform);
    let Some(text) = input(MAX_TITLE_INPUT)? else { return Ok(()) };
    let Some(data) = object_of(&text)? else { return Ok(()) };
    let id = data["conversation_id"].as_str().filter(|id| is_uuid(id));
    let saved_title = data["conversation_title"].as_str().unwrap_or_default();
    let title = if id.is_some() { valid_agy_title(saved_title) } else { "" };
    let folder = absolute_path(&data["workspace"]).or_else(|| absolute_path(&data["cwd"])).unwrap_or_default();
    match path::basename(&folder) {
        _ if !title.is_empty() => title.clone_into(label),
        "" => {}
        name => *label = format!("agy · {name}"),
    }
    let dir = records_dir("agy", tools.env, home, platform);
    let Some(id) = id else {
        reply.give(label);
        return Ok(());
    };
    let file = path::join(&[&dir, &id.to_lowercase()]);
    if !title.is_empty() && read_agy_title(&format!("{file}.title"), platform) != title {
        create_private_dir(&dir)?;
        write_record(&format!("{file}.title"), title.as_bytes())?;
    }
    reply.give(label);
    if platform.is_windows() {
        return Ok(());
    }
    // A resumed conversation runs in a new agy process, which gives no hook event before the next turn.
    let Some(old) = old_record(&format!("{file}.json"), platform) else { return Ok(()) };
    if agy_process(tools.parent_pid(), tools.read).is_some_and(|agy| !old.is_of(&agy)) {
        let field = |key| old.value.get(key).cloned();
        let fields = [
            ("hookEventName", Some("SessionStart".into())),
            ("conversationId", Some(id.into())),
            ("workspacePaths", field("workspace").map(|workspace| vec![workspace].into())),
            ("transcriptPath", field("transcriptMtimePath")),
            ("parentConversationId", field("parentConversationId")),
            ("agentName", field("agentName")),
        ];
        let hook = present(fields);
        write_agy_record(&hook, &RecordTools { dir: Some(&dir), ..*tools })?;
    }
    Ok(())
}
