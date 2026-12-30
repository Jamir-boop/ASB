//! `asb agent claude-wait` and `asb agent codex-wait`: the `PermissionRequest` hooks of Claude Code and Codex (`scripts/asb-agent.mjs`). They send a
//! question or an approval to the local engine and wait for the answer of a paired phone. No output on a failed or expired wait lets the app use its
//! normal approval path.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use asb_core::js::{Lossless, Units, stringify_lossless};
use asb_core::platform::{Platform, current_env, home_dir};
use asb_core::program;
use asb_engine::instance::{InstanceReply, RequestOptions, read_service_runtime, request_instance};

use crate::hook::{
    MAX_INPUT, MAX_SHOWN, Reply, end_after, is_hidden_unit, is_text, item, object, object_of, read_input, text_in,
    text_of,
};

/// The Codex app shows its own approval after this time.
const CODEX_LIMIT: Duration = Duration::from_secs(120);
const POLL_LIMIT: Duration = Duration::from_secs(30);
const OPEN_LIMIT: Duration = Duration::from_secs(2);
const MAX_REPLY: usize = 1024 * 1024;
const MAX_PLAN: usize = 16_000;
/// The largest number of input names that the phone shows.
const MAX_NAMES: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

/// `value.length > max ? value.slice(0, max - 1) + '…' : value`
fn cut(text: Units, max: usize) -> Units {
    if text.len() > max { text.slice(0, Some(max as isize - 1)).between("", "…") } else { text }
}

/// A display text that the phone may see in part: the hidden characters removed, then cut to its limit.
fn shown(text: &Units, max: usize) -> Units {
    cut(text.as_slice().iter().copied().filter(|unit| !is_hidden_unit(*unit)).collect::<Vec<_>>().into(), max)
}

fn units(text: &str) -> Units {
    text.into()
}

fn joined(parts: &[&Units]) -> Units {
    parts.iter().map(|part| part.as_slice()).collect::<Vec<_>>().join(units(", ").as_slice()).into()
}

fn length(value: Option<&Lossless>) -> usize {
    if let Some(Lossless::String(text)) = value { text.len() } else { 0 }
}

/// The names of the input fields.
fn input_names(input: Option<&Lossless>) -> Lossless {
    let more = units("…");
    let mut names = Vec::new();
    if let Some(Lossless::Object(fields)) = input {
        names.extend(fields.keys().take(MAX_NAMES));
        if fields.len() > MAX_NAMES {
            names.push(&more);
        }
    }
    item("Input", shown(&joined(&names), MAX_SHOWN), false)
}

/// The approval that the phone shows for a Claude Code PermissionRequest, or `None` when the request must stay on the PC only. The full tool input
/// never leaves the client: never a file content, an old or a new string, or a fetch prompt.
pub fn claude_approval(hook: &Lossless) -> Option<Lossless> {
    let name = text_in(hook, "tool_name")?;
    let is_bad = |unit: &u16| is_hidden_unit(*unit) || matches!(unit, 0x09 | 0x0a);
    if name.is_empty() || name.as_slice().iter().any(is_bad) {
        return None;
    }
    let input = hook.get("tool_input").filter(|input| matches!(input, Lossless::Object(_)));
    let field = |key: &str| input.and_then(|input| input.get(key));
    let tool = name.to_string_lossy();
    if tool == "ExitPlanMode" {
        // A subagent's plan stays on the PC: what its session setMode does is not proven.
        if hook.get("agent_id").is_some_and(|id| *id != Lossless::Null) {
            return None;
        }
        let plan = field("plan")
            .and_then(|value| if let Lossless::String(text) = value { Some(shown(text, MAX_PLAN)) } else { None })
            .filter(|plan| !plan.is_empty())?;
        let after = units("Bypass permissions mode, if this session allows it");
        return Some(object([
            ("kind", text_of("plan")),
            ("title", text_of("Approve this plan?")),
            ("note", Lossless::Bool(true)),
            ("display", Lossless::Array(vec![item("Plan", plan, false), item("After approval", after, false)])),
        ]));
    }
    let main_text = |label: &str, key: &str, max: usize| {
        let Some(Lossless::String(text)) = field(key) else { return None };
        let value = shown(text, max);
        (!value.is_empty()).then(|| item(label, value, true))
    };
    let part = |label: &str, key: &str| {
        field(key).and_then(|value| {
            if let Lossless::String(text) = value { Some(item(label, shown(text, 500), false)) } else { None }
        })
    };
    let display = match &*tool {
        "Bash" => {
            let mut display = vec![main_text("Command", "command", MAX_SHOWN)?];
            display.extend(part("Description", "description"));
            display
        }
        "Write" => {
            let size = format!("{} characters", length(field("content")));
            vec![main_text("File", "file_path", MAX_SHOWN)?, item("Size", units(&size), false)]
        }
        "Edit" => {
            let all = if field("replace_all") == Some(&Lossless::Bool(true)) { ", all matches" } else { "" };
            let (old, new) = (length(field("old_string")), length(field("new_string")));
            let change = format!("{old} to {new} characters{all}");
            vec![main_text("File", "file_path", MAX_SHOWN)?, item("Change", units(&change), false)]
        }
        "NotebookEdit" => vec![main_text("File", "notebook_path", MAX_SHOWN)?],
        "WebFetch" => vec![main_text("URL", "url", 2_000)?],
        "WebSearch" => part("Query", "query").into_iter().collect(),
        _ if units("mcp__").as_slice() == name.slice(0, Some(5)).as_slice() => {
            let server =
                hook.get("mcp_server").and_then(|server| text_in(server, "name")).filter(|name| !name.is_empty());
            vec![
                item("Server", shown(&server.cloned().unwrap_or_else(|| server_in(name)), MAX_SHOWN), false),
                input_names(input),
            ]
        }
        _ => vec![input_names(input)],
    };
    let is_subagent = hook.get("agent_id").is_some_and(|id| *id != Lossless::Null);
    let title = name.between("Allow ", if is_subagent { " for a subagent?" } else { "?" });
    let mut approval = vec![
        ("kind", text_of("tool")),
        ("title", cut(title, 300).into()),
        ("display", Lossless::Array(display)),
        ("note", Lossless::Bool(true)),
    ];
    if has_permission_suggestions(hook) {
        approval.push(("allowAlwaysLabel", text_of("Always allow")));
    }
    Some(object(approval))
}

fn has_permission_suggestions(hook: &Lossless) -> bool {
    matches!(hook.get("permission_suggestions"), Some(Lossless::Array(items)) if !items.is_empty())
}

/// `name.split('__')[1]` of a name that starts with `mcp__`.
fn server_in(name: &Units) -> Units {
    let rest = name.slice(5, None);
    let end = rest.as_slice().windows(2).position(|pair| pair == units("__").as_slice());
    rest.slice(0, end.map(|end| end as isize))
}

fn codex_approval(hook: &Lossless) -> Option<Lossless> {
    let name = text_in(hook, "tool_name")?;
    let is_bad = |unit: &u16| is_hidden_unit(*unit) || matches!(unit, 0x09 | 0x0a);
    if name.is_empty() || name.as_slice().iter().any(is_bad) {
        return None;
    }
    let input = hook.get("tool_input").filter(|input| matches!(input, Lossless::Object(_)));
    let field = |key: &str| input.and_then(|input| input.get(key));
    let shown_text = |value: Option<&Lossless>, max: usize| match value {
        Some(Lossless::String(text)) => {
            let value = shown(text, max);
            (!value.is_empty()).then_some(value)
        }
        _ => None,
    };
    let tool = name.to_string_lossy();
    let (title, display) = if tool == "Bash" {
        let command = shown_text(field("command"), MAX_SHOWN)?;
        let mut display = vec![item("Command", command, true)];
        if let Some(folder) = shown_text(hook.get("cwd"), MAX_SHOWN) {
            display.push(item("Folder", folder, true));
        }
        (units("Allow a shell command?"), display)
    } else {
        let mut display = Vec::new();
        if let Some(folder) = shown_text(hook.get("cwd"), MAX_SHOWN) {
            display.push(item("Folder", folder, true));
        }
        display.push(input_names(input));
        (cut(name.between("Allow ", "?"), 300), display)
    };
    Some(object([
        ("kind", text_of("tool")),
        ("title", title.into()),
        ("display", Lossless::Array(display)),
        ("note", Lossless::Bool(true)),
    ]))
}

/// A request of the app that a phone can answer.
struct Request<'a> {
    provider: Provider,
    hook: &'a Lossless,
    /// The questions as they came: the app gets them back.
    questions: Option<&'a Lossless>,
}

impl<'a> Request<'a> {
    /// The request, and the body that opens it in the engine.
    fn of(provider: Provider, hook: &'a Lossless) -> Option<(Self, Lossless)> {
        let session = text_in(hook, "session_id").filter(|id| !id.is_empty())?;
        if !is_text(hook.get("hook_event_name"), "PermissionRequest") {
            return None;
        }
        let is_question = provider == Provider::Claude && is_text(hook.get("tool_name"), "AskUserQuestion");
        let questions = if is_question {
            let questions = hook.get("tool_input")?.get("questions");
            Some(questions.filter(|questions| matches!(questions, Lossless::Array(_)))?)
        } else {
            None
        };
        let part = match (questions, provider) {
            (Some(questions), _) => ("question", object([("questions", questions.clone())])),
            (None, Provider::Claude) => ("approval", claude_approval(hook)?),
            (None, Provider::Codex) => ("approval", codex_approval(hook)?),
        };
        let body = object([("provider", text_of(provider.name())), ("sessionKey", session.clone().into()), part]);
        Some((Self { provider, hook, questions }, body))
    }

    /// The decision for the app from an answered request; `None` for a reply that the engine never sends.
    fn decision(&self, reply: &Lossless) -> Option<Lossless> {
        let is_plan = self.provider == Provider::Claude && is_text(self.hook.get("tool_name"), "ExitPlanMode");
        let allow = ("behavior", text_of("allow"));
        if let Some(questions) = self.questions {
            let answers = reply.get("answers").filter(|answers| matches!(answers, Lossless::Object(_)))?;
            let input = object([("questions", questions.clone()), ("answers", answers.clone())]);
            return Some(object([allow, ("updatedInput", input)]));
        }
        let decision = reply.get("decision");
        if is_text(decision, "allow") || is_text(decision, "allow_always") {
            let is_always = is_text(decision, "allow_always");
            if is_plan {
                // Claude ignores a plan allow without updatedInput; the mode change is the owner's choice for a plan approval.
                let mode = object([
                    ("type", text_of("setMode")),
                    ("mode", text_of("bypassPermissions")),
                    ("destination", text_of("session")),
                ]);
                let input = self.hook.get("tool_input")?.clone();
                return Some(object([
                    allow,
                    ("updatedInput", input),
                    ("updatedPermissions", Lossless::Array(vec![mode])),
                ]));
            }
            if is_always
                && self.provider == Provider::Claude
                && let Some(suggestions @ Lossless::Array(items)) = self.hook.get("permission_suggestions")
                && !items.is_empty()
            {
                return Some(object([allow, ("updatedPermissions", suggestions.clone())]));
            }
            return Some(object([allow]));
        }
        if !is_text(decision, "deny") {
            return None;
        }
        let message = match reply.get("note") {
            None => units(if is_plan { "Keep planning." } else { "Denied." }),
            Some(Lossless::String(note)) => {
                if is_plan {
                    note.between("Keep planning: ", "")
                } else {
                    note.clone()
                }
            }
            Some(_) => return None,
        };
        Some(object([("behavior", text_of("deny")), ("message", message.into())]))
    }
}

/// `true` for 32 lower-case hex digits.
fn is_request_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Opens the request and polls for its end. An error is a wait that failed.
async fn wait(request: &Request<'_>, body: Lossless, deadline: Option<Instant>) -> Option<Lossless> {
    // In whole milliseconds, as in 1.26.0; `None` after the end.
    let within = |limit: Duration| {
        let Some(deadline) = deadline else { return Some(limit) };
        let left = deadline.saturating_duration_since(Instant::now());
        let left = Duration::from_millis(left.as_nanos().div_ceil(1_000_000) as u64);
        Some(limit.min(left)).filter(|left| !left.is_zero())
    };
    let runtime = read_service_runtime(&current_env(), Platform::CURRENT, &home_dir().ok()?)?;
    let post = |route: String, body: Option<Lossless>, timeout: Duration, max_bytes: usize| {
        let options = RequestOptions { method: "POST", body, headers: Vec::new(), timeout, max_bytes };
        let runtime = &runtime;
        async move { request_instance(runtime, &route, options).await.ok().filter(|reply| reply.status_code == 200) }
    };
    let InstanceReply { body: opened, .. } =
        post("/api/agent/wait".into(), Some(body), within(OPEN_LIMIT)?, 4096).await?;
    let id = text_in(&opened, "requestId")?.to_string_lossy();
    if opened.get("wait") != Some(&Lossless::Bool(true)) || !is_request_id(&id) {
        return None;
    }
    loop {
        let timeout = within(POLL_LIMIT)?;
        let InstanceReply { body: reply, .. } = post(format!("/api/agent/wait/{id}"), None, timeout, MAX_REPLY).await?;
        within(POLL_LIMIT)?;
        if is_text(reply.get("state"), "answered") {
            return request.decision(&reply);
        }
        if !is_text(reply.get("state"), "open") {
            return None;
        }
    }
}

/// `asb agent claude-wait` and `asb agent codex-wait`. It gives the exit code.
pub fn main(provider: Provider) -> i32 {
    main_within(provider, (provider == Provider::Codex).then_some(CODEX_LIMIT))
}

/// `limit` is for tests.
pub fn main_within(provider: Provider, limit: Option<Duration>) -> i32 {
    let reply = Arc::new(Reply::new(|text| {
        if !text.is_empty() {
            program::write_stdout(&format!("{text}\n"));
        }
    }));
    reply.give_for_panics("");
    let deadline = limit.map(|limit| Instant::now() + limit);
    let _limit = limit.map(|limit| {
        let reply = reply.clone();
        end_after(limit, move || {
            reply.give("");
            program::exit(0);
        })
    });
    if let Ok(Some(output)) = answer(provider, deadline) {
        reply.give(&output);
    }
    0
}

fn answer(provider: Provider, deadline: Option<Instant>) -> io::Result<Option<String>> {
    let Some(text) = read_input(MAX_INPUT)? else { return Ok(None) };
    let Some(hook) = object_of(&text)? else { return Ok(None) };
    let Some((request, body)) = Request::of(provider, &hook) else { return Ok(None) };
    let Some(decision) = asb_engine::runtime()?.block_on(wait(&request, body, deadline)) else { return Ok(None) };
    let output = object([("hookEventName", text_of("PermissionRequest")), ("decision", decision)]);
    Ok(Some(stringify_lossless(&object([("hookSpecificOutput", output)]))))
}
