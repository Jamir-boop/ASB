//! `asb agent mcode-hook <event>`: the hook client of MiniMax Code (mcode) (`scripts/asb-mcode-hook.mjs`). It keeps one record per session, sends a
//! question or an approval to the local engine for a paired phone, and lets a Stop take a message from the mailbox of its session.

use std::io;
use std::path::Path;
use std::sync::Arc;

use asb_core::agy::mailbox::StopHook;
use asb_core::focus::ProcessIdentity;
use asb_core::js::{Lossless, Units, stringify_lossless};
use asb_core::mcode::live::{
    McodeProcess, is_mcode_session_id, mcode_ask_file, mcode_process, mcode_records_dir, mcode_windows_process,
    mcode_wt_file,
};
use asb_core::mcode::mailbox::{mcode_mailbox_dir, take_mcode_mailbox};
use asb_core::path;
use asb_core::platform::{current_env, home_dir};
use asb_core::program;
use asb_core::requests::{checked_approval, checked_questions};
use asb_core::runtime_text::remove_file;
use asb_core::safe_file::{create_private_dir, read_record};

use crate::hook::{
    MAX_INPUT, MAX_SHOWN, RecordTools, Reply, is_text, is_truthy, item, object, object_of, open_request, read_input,
    text_in, text_of, write_record,
};

const NEUTRAL: &str = "{}";
/// The largest header of a question in ASB.
const MAX_HEADER: isize = 100;

/// The state of an event, and the name of the agy event with the same meaning, which the record has.
fn next_state(event: &str) -> Option<(&'static str, &'static str)> {
    Some(match event {
        "SessionStart" => ("idle", "SessionStart"),
        "UserPromptSubmit" | "PreToolUse" => ("working", "PreInvocation"),
        "PermissionRequest" => ("question", "PreToolUse"),
        "PostToolUse" => ("working", "PostToolUse"),
        "Stop" => ("done", "Stop"),
        _ => return None,
    })
}

fn session_id(hook: &Lossless) -> Option<String> {
    Some(text_in(hook, "session_id")?.to_string_lossy()).filter(|id| is_mcode_session_id(id))
}

/// Writes the record of the session and gives it; `None` for an event that has none.
pub fn write_mcode_record(hook: &Lossless, tools: &RecordTools) -> io::Result<Option<Lossless>> {
    // The time of the event: the lookup of the agent can need seconds on Windows.
    let now_ms = tools.now_ms();
    let (home, platform) = (tools.home()?, tools.platform);
    let next = text_in(hook, "hook_event_name").and_then(|event| next_state(&event.to_string_lossy()));
    let folder = text_in(hook, "cwd").filter(|folder| path::is_absolute(&folder.to_string_lossy()));
    let (Some((state, event)), Some(id), Some(folder)) = (next, session_id(hook), folder) else { return Ok(None) };
    let dir = tools.dir.map_or_else(|| mcode_records_dir(tools.env, home, platform), str::to_owned);
    let file = path::join(&[&dir, &format!("{id}.json")]);
    let previous = read_record(&file, platform).map(Lossless::from);
    let old =
        |key: &str| previous.as_ref().and_then(|record| record.get(key)).filter(|value| is_truthy(value)).cloned();
    let start_pid = tools.start_pid.unwrap_or_else(std::process::id);
    // The search runs at each event: a resumed session runs in a new mcode process. A Windows lookup starts PowerShell, so it runs only at SessionStart
    // or when the recorded process is gone; Windows has no kitty fields.
    let is_old_alive =
        || matches!(old("agyPid"), Some(Lossless::Number(pid)) if is_pid(pid) && (tools.is_alive)(pid as u32));
    let mut found: Option<McodeProcess> = None;
    let process = if !platform.is_windows() {
        found = mcode_process(start_pid, tools.read);
        found.as_ref().map(|process| fields_of(&process.identity))
    } else if event == "SessionStart" || !is_old_alive() {
        mcode_windows_process(start_pid, tools.run).as_ref().map(fields_of)
    } else {
        Some([old("agyPid"), previous.as_ref().and_then(|record| record.get("agyStartTicks")).cloned()])
    };
    let [pid, ticks] = process.unwrap_or_default();
    let [window_id, kitty_pid, listen_on] = match &found {
        _ if platform.is_windows() => [None, None, None],
        Some(process) => [&process.kitty_window_id, &process.kitty_pid, &process.kitty_listen_on]
            .map(|value| value.as_deref().map(text_of)),
        None => ["kittyWindowId", "kittyPid", "kittyListenOn"].map(old),
    };
    let fields = [
        ("conversationId", Some(text_of(&id))),
        ("workspace", Some(folder.clone().into())),
        ("state", Some(text_of(state))),
        ("stateAtMs", Some(now_ms.clone())),
        ("event", Some(text_of(event))),
        ("createdAtMs", Some(old("createdAtMs").unwrap_or_else(|| now_ms.clone()))),
        ("agyPid", pid),
        ("agyStartTicks", ticks),
        ("kittyWindowId", window_id),
        ("kittyPid", kitty_pid),
        ("kittyListenOn", listen_on),
    ];
    let record = object(fields.into_iter().filter_map(|(key, value)| Some((key, value?))));
    create_private_dir(&dir)?;
    write_record(&file, stringify_lossless(&record).as_bytes())?;
    // The time of this `ask_user` call, before the question goes to the engine: a phone answer of an older request types nothing.
    if is_text(hook.get("hook_event_name"), "PreToolUse") && is_text(hook.get("tool_name"), "ask_user") {
        write_record(&mcode_ask_file(&dir, &id), stringify_lossless(&object([("askAtMs", now_ms)])).as_bytes())?;
    }
    Ok(Some(record))
}

fn is_pid(value: f64) -> bool {
    value.fract() == 0.0 && (1.0..=f64::from(u32::MAX)).contains(&value)
}

fn fields_of(process: &ProcessIdentity) -> [Option<Lossless>; 2] {
    [Some(Lossless::Number(process.pid.into())), Some(text_of(&process.start_ticks))]
}

/// The body of `POST /api/agent/wait`.
fn request_body(hook: &Lossless, kind: &str, value: Lossless) -> Option<Lossless> {
    let id = session_id(hook)?;
    Some(object([("provider", text_of("mcode")), ("sessionKey", text_of(&id)), (kind, value)]))
}

/// The ASB question of an mcode `ask_user` call, or `None` when the input does not fit the limits.
pub fn mcode_question_body(hook: &Lossless) -> Option<Lossless> {
    let input = hook.get("tool_input")?;
    if input.get("mode").is_some_and(|mode| !is_text(Some(mode), "questionnaire")) {
        return None;
    }
    let Some(Lossless::Array(steps)) = input.get("steps") else { return None };
    let option = |option: &Lossless| {
        let label = text_in(option, "label")?.trim();
        let description = text_in(option, "description").map(Units::trim).filter(|description| !description.is_empty());
        let fields = [("label", Some(label)), ("description", description)];
        Some(object(fields.into_iter().filter_map(|(key, value)| Some((key, value?.into())))))
    };
    let question = |step: &Lossless| {
        let question = text_in(step, "question")?.trim();
        let Some(Lossless::Array(options)) = step.get("options") else { return None };
        if !(2..=4).contains(&options.len()) {
            return None;
        }
        let options = options.iter().map(option).collect::<Option<_>>()?;
        // mcode trims each text before it shows it; the header is cut to the limit of ASB.
        let header = text_in(step, "header").map(|header| header.trim().slice(0, Some(MAX_HEADER)));
        let fields = [
            ("question", Some(question.into())),
            ("header", header.filter(|header| !header.is_empty()).map(Lossless::from)),
            ("options", Some(Lossless::Array(options))),
            ("multiSelect", Some(Lossless::Bool(is_text(step.get("selectionMode"), "multiple")))),
        ];
        Some(object(fields.into_iter().filter_map(|(key, value)| Some((key, value?)))))
    };
    let questions = Lossless::Array(steps.iter().map(question).collect::<Option<_>>()?);
    checked_questions(&questions)?;
    request_body(hook, "question", object([("questions", questions)]))
}

/// `[A-Za-z0-9_.:-]{1,100}`
fn is_tool_name(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
}

/// The ASB approval of a PermissionRequest: the tool name, and the command or the file when the input has one. No deny note.
pub fn mcode_approval_body(hook: &Lossless) -> Option<Lossless> {
    let name = text_in(hook, "tool_name")?.to_string_lossy();
    if !is_tool_name(&name) {
        return None;
    }
    let input = hook.get("tool_input");
    let text = |key: &str| input.and_then(|input| input.get(key)).filter(|value| matches!(value, Lossless::String(_)));
    let mut display = vec![item("Tool", (&*name).into(), true)];
    let detail = text("command").map(|command| ("Command", command));
    if let Some((label, Lossless::String(value))) =
        detail.or_else(|| Some(("File", text("path").or_else(|| text("file_path"))?)))
    {
        let clean: Units = value
            .as_slice()
            .iter()
            .copied()
            .filter(|unit| !crate::hook::is_hidden_unit(*unit))
            .collect::<Vec<_>>()
            .into();
        let clean = if clean.len() > MAX_SHOWN {
            clean.slice(0, Some(MAX_SHOWN as isize - 1)).between("", "…")
        } else {
            clean
        };
        if !clean.is_empty() {
            display.push(item(label, clean, true));
        }
    }
    let approval = checked_approval(&object([
        ("kind", text_of("tool")),
        ("title", text_of(&format!("Allow {name}?"))),
        ("display", Lossless::Array(display)),
        ("note", Lossless::Bool(false)),
        ("allowLabel", text_of("Allow")),
        ("allowAlwaysLabel", text_of("Always allow matching actions")),
    ]))?;
    request_body(hook, "approval", approval.to_json())
}

/// The output of the hook; `None` for no output at all, as in 1.26.0 for an input that is too large or does not fit the event. `write` and `post` are
/// for tests.
pub fn mcode_hook(
    event: Option<&str>,
    input: impl FnOnce(usize) -> io::Result<Option<String>>,
    tools: &RecordTools,
    write: impl FnOnce(&Lossless, &RecordTools) -> io::Result<Option<Lossless>>,
    post: impl FnOnce(Lossless),
) -> Option<String> {
    run(event, input, tools, write, post).unwrap_or_else(|_| Some(NEUTRAL.to_owned()))
}

fn run(
    event: Option<&str>,
    input: impl FnOnce(usize) -> io::Result<Option<String>>,
    tools: &RecordTools,
    write: impl FnOnce(&Lossless, &RecordTools) -> io::Result<Option<Lossless>>,
    post: impl FnOnce(Lossless),
) -> io::Result<Option<String>> {
    let neutral = Ok(Some(NEUTRAL.to_owned()));
    let Some(text) = input(MAX_INPUT)? else { return Ok(None) };
    let Some(hook) = object_of(&text)? else { return Ok(None) };
    let name = hook.get("hook_event_name");
    if !event.map_or(name.is_none(), |event| is_text(name, event)) {
        return Ok(None);
    }
    if event == Some("SessionEnd") {
        // mcode 0.8.9 sends idle_timeout (TUI still open) and archive as "other"; the record stays unless the reason is logout or archive.
        let is_end = ["archive", "logout"].iter().any(|reason| is_text(hook.get("reason"), reason));
        if let Some(id) = session_id(&hook).filter(|_| is_end) {
            let dir = match tools.dir {
                Some(dir) => dir.to_owned(),
                None => mcode_records_dir(tools.env, tools.home()?, tools.platform),
            };
            for file in
                [path::join(&[&dir, &format!("{id}.json")]), mcode_wt_file(&dir, &id), mcode_ask_file(&dir, &id)]
            {
                remove_file(Path::new(&file))?;
            }
        }
        return neutral;
    }
    // A subagent tool event has the ID of the agent and the child's session ID: no record, no request.
    if hook.get("agent_id").is_some_and(|id| *id != Lossless::Null) {
        return neutral;
    }
    write(&hook, tools)?;
    let body = match event {
        Some("PreToolUse") if is_text(hook.get("tool_name"), "ask_user") => mcode_question_body(&hook),
        Some("PermissionRequest") => mcode_approval_body(&hook),
        _ => None,
    };
    if let Some(body) = body {
        post(body);
    }
    if event == Some("Stop") {
        let id = text_in(&hook, "session_id").map(Units::to_string_lossy).unwrap_or_default();
        let continuation_active = hook.get("continuationActive") == Some(&Lossless::Bool(true));
        if let Some(text) = take_mcode_mailbox(&StopHook { conversation_id: &id, continuation_active }, tools.env)? {
            return Ok(Some(stringify_lossless(&object([("decision", text_of("block")), ("reason", text.into())]))));
        }
    }
    neutral
}

/// `asb agent mcode-hook <event>`: `args` starts with the event. It gives the exit code.
pub fn main(args: &[String]) -> i32 {
    let reply = Arc::new(Reply::new(|text| program::write_stdout(&format!("{text}\n"))));
    reply.give_for_panics(NEUTRAL);
    let (env, home) = (current_env(), home_dir().ok());
    let tools = RecordTools::system(&env, home.as_deref());
    let post = |body| {
        // mcode strips the XDG variables from hook environments, so the runtime file of the engine is in the folder of the mailbox. Windows keeps it in
        // LOCALAPPDATA, which the hook environment has.
        let mut env = env.clone();
        if !tools.platform.is_windows() {
            let Some(mailbox) = mcode_mailbox_dir(&env) else { return };
            env.insert("XDG_RUNTIME_DIR".to_owned(), path::dirname(&mailbox).to_owned());
        }
        if let Some(home) = &home {
            open_request(&env, tools.platform, home, body);
        }
    };
    if let Some(text) = mcode_hook(args.first().map(String::as_str), read_input, &tools, write_mcode_record, post) {
        reply.give(&text);
    }
    0
}
