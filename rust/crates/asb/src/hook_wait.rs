//! `asb agent claude-wait` and `asb agent codex-wait`: the `PermissionRequest` hooks of Claude Code and Codex (`scripts/asb-agent.mjs`). They send a
//! question or an approval to the local engine and wait for the answer of a paired phone. No output on a failed or expired wait lets the app use its
//! normal approval path.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use asb_core::js::{self, Lossless};
use asb_core::platform::{Platform, current_env, home_dir};
use asb_core::program;
use asb_core::requests::is_hidden;
use asb_engine::instance::{RequestOptions, read_service_runtime, request_instance};
use serde_json::{Value, json};

use crate::hook::{MAX_INPUT, MAX_SHOWN, Reply, cut, end_after, item, object_of, read_input, shown};

/// The Codex app shows its own approval after this time.
const CODEX_LIMIT: Duration = Duration::from_secs(30);
const POLL_LIMIT: Duration = Duration::from_secs(30);
const OPEN_LIMIT: Duration = Duration::from_secs(2);
const MAX_REPLY: usize = 1024 * 1024;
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

/// The length of a text in UTF-16 units; 0 for another value.
fn length(value: &Value) -> usize {
    value.as_str().map_or(0, js::utf16_len)
}

/// The names of the input fields.
fn input_names(input: &Value) -> Value {
    let fields = input.as_object();
    let mut names: Vec<&str> =
        fields.into_iter().flat_map(|fields| fields.keys()).take(MAX_NAMES).map(String::as_str).collect();
    if fields.is_some_and(|fields| fields.len() > MAX_NAMES) {
        names.push("…");
    }
    item("Input", &shown(&names.join(", "), MAX_SHOWN), false)
}

/// The name of the tool, when a phone can show it.
fn tool_name(hook: &Value) -> Option<&str> {
    let is_bad = |char: char| is_hidden(char) || matches!(char, '\t' | '\n');
    hook["tool_name"].as_str().filter(|name| !name.is_empty() && !name.contains(is_bad))
}

/// `None` for a value that shows no text.
fn shown_text(value: &Value, max: usize) -> Option<String> {
    Some(shown(value.as_str()?, max)).filter(|text| !text.is_empty())
}

/// The approval that the phone shows for a Claude Code PermissionRequest, or `None` when the request must stay on the PC only. The full tool input
/// never leaves the client: never a file content, an old or a new string, or a fetch prompt.
pub fn claude_approval(hook: &Value) -> Option<Value> {
    let name = tool_name(hook)?;
    let input = &hook["tool_input"];
    let is_subagent = !hook["agent_id"].is_null();
    if name == "ExitPlanMode" {
        // A subagent's plan stays on the PC: what its session setMode does is not proven.
        if is_subagent {
            return None;
        }
        let plan = shown_text(&input["plan"], MAX_SHOWN)?;
        let after = "Bypass permissions mode, if this session allows it";
        return Some(json!({
            "kind": "plan",
            "title": "Approve this plan?",
            "note": true,
            "display": [item("Plan", &plan, false), item("After approval", after, false)]
        }));
    }
    let main_text = |label: &str, key: &str, max: usize| Some(item(label, &shown_text(&input[key], max)?, true));
    let part = |label: &str, key: &str| Some(item(label, &shown(input[key].as_str()?, 500), false));
    let display = match name {
        "Bash" => {
            let mut display = vec![main_text("Command", "command", MAX_SHOWN)?];
            display.extend(part("Description", "description"));
            display
        }
        "Write" => {
            let size = format!("{} characters", length(&input["content"]));
            vec![main_text("File", "file_path", MAX_SHOWN)?, item("Size", &size, false)]
        }
        "Edit" => {
            let all = if input["replace_all"] == true { ", all matches" } else { "" };
            let (old, new) = (length(&input["old_string"]), length(&input["new_string"]));
            let change = format!("{old} to {new} characters{all}");
            vec![main_text("File", "file_path", MAX_SHOWN)?, item("Change", &change, false)]
        }
        "NotebookEdit" => vec![main_text("File", "notebook_path", MAX_SHOWN)?],
        "WebFetch" => vec![main_text("URL", "url", 2_000)?],
        "WebSearch" => part("Query", "query").into_iter().collect(),
        _ => {
            let server = name.strip_prefix("mcp__").map(|rest| {
                let named = hook["mcp_server"]["name"].as_str().filter(|name| !name.is_empty());
                let in_name = rest.split_once("__").map_or(rest, |(server, _)| server);
                item("Server", &shown(named.unwrap_or(in_name), MAX_SHOWN), false)
            });
            server.into_iter().chain([input_names(input)]).collect()
        }
    };
    let title = format!("Allow {name}{}", if is_subagent { " for a subagent?" } else { "?" });
    let mut approval = json!({ "kind": "tool", "title": cut(&title, 300), "display": display, "note": true });
    if has_permission_suggestions(hook) {
        approval["allowAlwaysLabel"] = "Always allow".into();
    }
    Some(approval)
}

fn has_permission_suggestions(hook: &Value) -> bool {
    hook["permission_suggestions"].as_array().is_some_and(|items| !items.is_empty())
}

fn codex_approval(hook: &Value) -> Option<Value> {
    let name = tool_name(hook)?;
    let input = &hook["tool_input"];
    let folder = shown_text(&hook["cwd"], MAX_SHOWN).map(|folder| item("Folder", &folder, true));
    let (title, display) = if name == "Bash" {
        let command = item("Command", &shown_text(&input["command"], MAX_SHOWN)?, true);
        ("Allow a shell command?".to_owned(), [Some(command), folder])
    } else {
        (cut(&format!("Allow {name}?"), 300), [folder, Some(input_names(input))])
    };
    let display: Vec<_> = display.into_iter().flatten().collect();
    Some(json!({ "kind": "tool", "title": title, "display": display, "note": true }))
}

/// A request of the app that a phone can answer.
struct Request<'a> {
    provider: Provider,
    hook: &'a Value,
    /// The questions as they came: the app gets them back.
    questions: Option<&'a Value>,
}

impl<'a> Request<'a> {
    /// The request, and the body that opens it in the engine.
    fn of(provider: Provider, hook: &'a Value) -> Option<(Self, Value)> {
        let session = hook["session_id"].as_str().filter(|id| !id.is_empty())?;
        if hook["hook_event_name"] != "PermissionRequest" {
            return None;
        }
        let is_question = provider == Provider::Claude && hook["tool_name"] == "AskUserQuestion";
        let questions = is_question.then(|| &hook["tool_input"]["questions"]);
        let (key, part) = match (questions, provider) {
            (Some(questions), _) if questions.is_array() => ("question", json!({ "questions": questions })),
            (Some(_), _) => return None,
            (None, Provider::Claude) => ("approval", claude_approval(hook)?),
            (None, Provider::Codex) => ("approval", codex_approval(hook)?),
        };
        let mut body = json!({ "provider": provider.name(), "sessionKey": session, key: part });
        if provider == Provider::Codex {
            body["closeBeforeCodexHookEnds"] = true.into();
        }
        Some((Self { provider, hook, questions }, body))
    }

    /// The decision for the app from an answered request; `None` for a reply that the engine never sends.
    fn decision(&self, reply: &Value) -> Option<Value> {
        let is_claude = self.provider == Provider::Claude;
        let is_plan = is_claude && self.hook["tool_name"] == "ExitPlanMode";
        if let Some(questions) = self.questions {
            let answers = Some(&reply["answers"]).filter(|answers| answers.is_object())?;
            return Some(
                json!({ "behavior": "allow", "updatedInput": { "questions": questions, "answers": answers } }),
            );
        }
        let decision = reply["decision"].as_str()?;
        if matches!(decision, "allow" | "allow_always") {
            let mut allow = json!({ "behavior": "allow" });
            if is_plan {
                // Claude ignores a plan allow without updatedInput; the mode change is the owner's choice for a plan approval.
                allow["updatedInput"] = self.hook.get("tool_input")?.clone();
                allow["updatedPermissions"] =
                    json!([{ "type": "setMode", "mode": "bypassPermissions", "destination": "session" }]);
            } else if decision == "allow_always" && is_claude && has_permission_suggestions(self.hook) {
                allow["updatedPermissions"] = self.hook["permission_suggestions"].clone();
            }
            return Some(allow);
        }
        if decision != "deny" {
            return None;
        }
        let message = match reply.get("note") {
            None if is_plan => "Keep planning.".to_owned(),
            None => "Denied.".to_owned(),
            Some(note) if is_plan => format!("Keep planning: {}", note.as_str()?),
            Some(note) => note.as_str()?.to_owned(),
        };
        Some(json!({ "behavior": "deny", "message": message }))
    }
}

/// `true` for 32 lower-case hex digits.
fn is_request_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Opens the request and polls for its end. An error is a wait that failed.
async fn wait(request: &Request<'_>, body: Value, deadline: Option<Instant>) -> Option<Value> {
    // In whole milliseconds, as in 1.26.0; `None` after the end.
    let within = |limit: Duration| {
        let Some(deadline) = deadline else { return Some(limit) };
        let left = deadline.saturating_duration_since(Instant::now());
        let left = Duration::from_millis(left.as_nanos().div_ceil(1_000_000) as u64);
        Some(limit.min(left)).filter(|left| !left.is_zero())
    };
    let runtime = read_service_runtime(&current_env(), Platform::CURRENT, &home_dir().ok()?)?;
    let post = |route: String, body: Option<Value>, timeout: Duration, max_bytes: usize| {
        let body = body.map(Lossless::from);
        let options = RequestOptions { method: "POST", body, headers: Vec::new(), timeout, max_bytes };
        let runtime = &runtime;
        async move {
            let reply = request_instance(runtime, &route, options).await.ok()?;
            (reply.status_code == 200).then(|| reply.body.to_value())
        }
    };
    let opened = post("/api/agent/wait".into(), Some(body), within(OPEN_LIMIT)?, 4096).await?;
    let id = opened["requestId"].as_str()?;
    if opened["wait"] != true || !is_request_id(id) {
        return None;
    }
    loop {
        let timeout = within(POLL_LIMIT)?;
        let reply = post(format!("/api/agent/wait/{id}"), None, timeout, MAX_REPLY).await?;
        within(POLL_LIMIT)?;
        match reply["state"].as_str()? {
            "answered" => return request.decision(&reply),
            "open" => {}
            _ => return None,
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
    let output = json!({ "hookEventName": "PermissionRequest", "decision": decision });
    Ok(Some(js::stringify(&json!({ "hookSpecificOutput": output }))))
}
