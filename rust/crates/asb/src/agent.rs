//! `asb agent`: the commands for the agents on this PC. `status`, `peers`, `sources`, `resolve-session`, and `open-session`
//! ask the running engine. `hooks` has the installers of the hook entries, and `hook_wait`, `hook_agy`, and `hook_mcode` are the hook programs.

mod engine;
pub mod hooks;
mod peers;
mod sources;
mod text;

use std::io;
use std::time::{Duration, Instant};

use asb_bridge::delivery::named_peer;
use asb_core::js::{self, Lossless};
use asb_core::path;
use asb_core::platform::{Platform, current_env, env_text, home_dir};
use asb_core::process::error_code;
use asb_core::program::{self, Origin};
use asb_core::references::parse_reference;
use asb_engine::instance::{RequestOptions, ServiceRuntime, read_service_runtime};
use serde_json::{Value, json};

use crate::{hook_agy, hook_mcode, hook_wait};
use engine::Engine;
use hooks::{HookReply, HookSetup};
use sources::SourceCommand;

const USAGE: &str = "Usage: asb agent status [--json] | peers [--json] | sources list [--json] | sources get <id|name> [--json] | sources add --file <json-file|-> [--json] | sources update <id|name> --file <json-file|-> [--json] | sources remove <id|name> [--json] | resolve-session <reference> [--source <source-id>] [--json] | open-session <reference> [--wait <seconds>] [--json] | claude-wait | codex-wait | agy-hook <event> | agy-hook install|remove|status [--file <path>] [--json] | mcode-hook install|remove|status [--file <path>] [--data-dir <dir>] [--json] | claude-hook install|remove|status [--config-dir <dir>] [--json] | codex-hook install|remove|status [--codex-home <dir>] [--json]";

/// `error.code` and `error.message`.
#[derive(Debug)]
struct Failure {
    /// Empty for none.
    code: String,
    message: String,
}

impl Failure {
    fn new(code: &str, message: &str) -> Self {
        Self { code: code.into(), message: message.into() }
    }

    fn usage() -> Self {
        Self::new("usage", USAGE)
    }

    fn into_json(self, default_code: &str) -> Value {
        let code = if self.code.is_empty() { default_code } else { &self.code };
        json!({ "code": code, "message": self.message })
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::new(&error_code(&error), &error.to_string())
    }
}

enum Command<'a> {
    Status,
    Peers,
    Resolve { reference: &'a str, source_id: Option<&'a str> },
    Open { reference: &'a str, wait_seconds: u64 },
    Sources(SourceCommand<'a>),
}

/// `args` still has each `--json`.
fn parse_args(args: &[String]) -> Result<Command<'_>, Failure> {
    let words: Vec<_> = args.iter().map(String::as_str).filter(|arg| *arg != "--json").collect();
    if args.len() > words.len() + 1 {
        return Err(Failure::usage());
    }
    let is_value = |word: &str| !word.is_empty() && !word.starts_with("--");
    let command = match words[..] {
        ["status"] => Command::Status,
        ["peers"] => Command::Peers,
        ["open-session", reference] if is_value(reference) => Command::Open { reference, wait_seconds: 0 },
        ["open-session", reference, "--wait", seconds]
            if is_value(reference) && !seconds.is_empty() && seconds.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            let wait_seconds = seconds.parse().ok().filter(|seconds| *seconds <= 60).ok_or_else(Failure::usage)?;
            Command::Open { reference, wait_seconds }
        }
        ["resolve-session", reference] if is_value(reference) => Command::Resolve { reference, source_id: None },
        ["resolve-session", reference, "--source", id] if is_value(reference) && is_source_id(id) => {
            Command::Resolve { reference, source_id: Some(id) }
        }
        ["sources", "list"] => Command::Sources(SourceCommand::List),
        ["sources", "get", id] if is_source_id(id) => Command::Sources(SourceCommand::Get(id)),
        ["sources", "remove", id] if is_source_id(id) => Command::Sources(SourceCommand::Remove(id)),
        ["sources", "add", "--file", file] if is_value(file) => Command::Sources(SourceCommand::Add { file }),
        ["sources", "update", id, "--file", file] if is_source_id(id) && is_value(file) => {
            Command::Sources(SourceCommand::Update { id, file })
        }
        _ => return Err(Failure::usage()),
    };
    Ok(command)
}

/// `^[a-z0-9][a-z0-9-]{0,79}$`
fn is_source_id(text: &str) -> bool {
    (1..=80).contains(&text.len())
        && !text.starts_with('-')
        && text.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// `remember_runtime` gets the engine as soon as its token can be in an output.
async fn run(args: &[String], home: &str, remember_runtime: &mut Option<ServiceRuntime>) -> Result<Value, Failure> {
    let command = parse_args(args)?;
    let input = if let Command::Sources(command) = &command { command.read_input()? } else { None };
    let env = current_env();
    let runtime = read_service_runtime(&env, Platform::CURRENT, home).ok_or_else(|| {
        Failure::new(
            "instance_unavailable",
            "No safe ASB runtime file is available. Start the current ASB desktop or service with XDG_RUNTIME_DIR set.",
        )
    })?;
    let engine = Engine { runtime: remember_runtime.insert(runtime) };
    let instance = engine.status(Duration::from_secs(2)).await?;
    let config_dir = || match env_text(&env, "CLAUDE_CONFIG_DIR") {
        folder if path::is_absolute(folder) => canonical(folder),
        _ => canonical(&path::join(&[home, ".claude"])),
    };
    match command {
        Command::Status => Ok(json!({ "ok": true, "command": "status", "instance": instance })),
        Command::Peers => peers::list(&engine.sources().await?.1, home),
        Command::Resolve { reference, source_id } => {
            resolve_session(&engine, &session_body(reference, source_id, &config_dir()?)).await
        }
        Command::Open { reference, wait_seconds } => {
            open_session(&engine, &session_body(reference, None, &config_dir()?), wait_seconds).await
        }
        Command::Sources(command) => sources::run(&engine, command, input).await,
    }
}

/// The real path of a folder; the normalized path when it does not exist.
fn canonical(folder: &str) -> io::Result<String> {
    match asb_core::runtime_text::uninterrupted(|| std::fs::canonicalize(folder)) {
        Ok(real) => Ok(asb_core::platform_paths::strip_windows_verbatim_path(&real.to_string_lossy())),
        Err(_) => path::resolve_here(folder),
    }
}

fn session_body(reference: &str, source_id: Option<&str>, config_dir: &str) -> Value {
    let mut body = json!({ "reference": reference, "configDir": config_dir });
    if let Some(id) = source_id {
        body["sourceId"] = id.into();
    }
    body
}

/// The reply to `resolve-session` or `open-session`, with no name that another agent cannot use.
async fn session_reply(engine: &Engine<'_>, command: &str, body: &Value) -> Result<Value, Failure> {
    let options = RequestOptions {
        method: "POST",
        body: Some(Lossless::from(body.clone())),
        timeout: Duration::from_secs(15),
        max_bytes: 16 * 1024,
        headers: Vec::new(),
    };
    let mut value = engine.api(&format!("/api/agent/{command}"), options).await?;
    let is_ok = match (value["apiVersion"].as_f64(), value["ok"].as_bool()) {
        (Some(1.0), Some(is_ok)) => is_ok,
        _ => return Err(Failure::new("invalid_response", "ASB sent an invalid resolve result.")),
    };
    if !is_ok {
        let text = |key: &str, default: &str| value[key].as_str().unwrap_or(default).to_owned();
        return Err(Failure {
            code: text("code", "invalid_response"),
            message: text("message", "ASB could not resolve the reference."),
        });
    }
    let is_name = |name: &str| !name.is_empty() && js::utf16_len(name) <= 256 && !has_hidden_letter(name);
    if !value["sendName"].as_str().is_some_and(is_name)
        && let Some(fields) = value.as_object_mut()
    {
        fields.shift_remove("sendName");
    }
    Ok(value)
}

/// `/[\p{C}\p{Zl}\p{Zp}]/u`. The header of a peer message has the same rule, and refuses `,`, `[`, and `]` too. A name with half an emoji has U+FFFD, which
/// it refuses.
fn has_hidden_letter(name: &str) -> bool {
    let is_hidden =
        |letter: char| !matches!(letter, ',' | '[' | ']') && named_peer(Some(&format!("x{letter}"))).is_none();
    name.chars().any(is_hidden)
}

async fn resolve_session(engine: &Engine<'_>, body: &Value) -> Result<Value, Failure> {
    let mut value = session_reply(engine, "resolve-session", body).await?;
    if let Some(reference) = value["identity"]["reference"].as_str().and_then(|text| parse_reference(text).ok()) {
        value["compactReference"] = reference.compact().into();
    }
    value["ok"] = true.into();
    value["command"] = "resolve-session".into();
    Ok(value)
}

async fn open_session(engine: &Engine<'_>, body: &Value, wait_seconds: u64) -> Result<Value, Failure> {
    let mut value = session_reply(engine, "open-session", body).await?;
    if !matches!(value["result"].as_str(), Some("live" | "opened" | "refused")) {
        return Err(Failure::new("invalid_response", "ASB sent an invalid open result."));
    }
    let start = Instant::now();
    let seconds = if value["result"] == "opened" { wait_seconds } else { 0 };
    for second in 1..=seconds {
        let until_poll = Duration::from_secs(second).saturating_sub(start.elapsed());
        if until_poll.is_zero() {
            continue;
        }
        tokio::time::sleep(until_poll).await;
        let resolved = session_reply(engine, "resolve-session", body).await?;
        if let Some(name) = resolved.get("sendName") {
            value["result"] = "live".into();
            value["sendName"] = name.clone();
            break;
        }
    }
    Ok(value)
}

/// `asb agent`. `args` are the words after it. It gives the exit code.
pub fn main(args: &[String]) -> i32 {
    let home = home_dir().unwrap_or_else(|error| uncaught("Error", &error.to_string()));
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let setup: fn(&[String], &HookSetup) -> io::Result<HookReply> = match words[..] {
        ["claude-wait"] => return hook_wait::main(hook_wait::Provider::Claude),
        ["codex-wait"] => return hook_wait::main(hook_wait::Provider::Codex),
        ["agy-hook", "install" | "remove" | "status", ..] => hooks::agy_hook_setup,
        ["mcode-hook", "install" | "remove" | "status", ..] => hooks::mcode_hook_setup,
        ["agy-hook", ..] => return hook_agy::main(&args[1..]),
        ["agy-title", ..] => return hook_agy::title_main(),
        ["mcode-hook", ..] => return hook_mcode::main(&args[1..]),
        ["claude-hook", ..] => hooks::claude_hook,
        ["codex-hook", ..] => hooks::codex_hook,
        _ => return engine_command(args, &home),
    };
    let env = current_env();
    let reply = setup(&args[1..], &HookSetup::new(&env));
    reply.unwrap_or_else(|error| uncaught("Error", &error.to_string())).code
}

fn uncaught(name: &str, message: &str) -> ! {
    program::uncaught(Origin::Exception, name, message)
}

fn engine_command(args: &[String], home: &str) -> i32 {
    let mut runtime = None;
    let result = match asb_engine::runtime() {
        Ok(program) => program.block_on(run(args, home, &mut runtime)),
        Err(error) => Err(error.into()),
    };
    let result = result.unwrap_or_else(|failure| {
        let word = |index: usize| args.get(index).map_or("", String::as_str);
        let command = if word(0) == "sources" { format!("sources.{}", word(1)) } else { word(0).to_owned() };
        json!({ "ok": false, "command": command, "error": failure.into_json("agent_error") })
    });
    let mut output = if args.iter().any(|arg| arg == "--json") { js::stringify(&result) } else { text::human(&result) };
    if let Some(runtime) = runtime {
        output = output.replace(&runtime.source_token, "[redacted]");
    }
    let is_ok = js::truthy(&result["ok"]);
    if is_ok {
        program::log(&output);
    } else {
        program::log_error(&output);
    }
    let is_open = result["command"] == "open-session";
    match (is_ok, result["result"].as_str()) {
        (true, Some("live")) if is_open => 0,
        (true, Some("opened")) if is_open => 3,
        (true, _) if is_open => 4,
        (true, _) => 0,
        (false, _) if result["error"]["code"] == "usage" => 2,
        (false, _) => 1,
    }
}
