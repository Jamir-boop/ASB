//! `asb agent`: the commands for the agents on this PC (`scripts/asb-agent.mjs`). `status`, `peers`, `sources`, `resolve-session`, and `open-session`
//! ask the running engine. `hooks` has the installers of the hook entries, and `hook_wait`, `hook_agy`, and `hook_mcode` are the hook programs.

mod engine;
pub mod hooks;
mod peers;
mod sources;
mod text;

use std::io;
use std::time::{Duration, Instant};

use asb_bridge::delivery::named_peer;
use asb_core::js::{Lossless, Units, stringify_lossless};
use asb_core::path;
use asb_core::platform::{Platform, current_env, env_text, home_dir};
use asb_core::process::error_code;
use asb_core::program::{self, Origin};
use asb_core::references::parse_reference;
use asb_engine::instance::{RequestOptions, ServiceRuntime, read_service_runtime};

use crate::hook::{is_text, is_truthy, object, text_in, text_of};
use crate::{hook_agy, hook_mcode, hook_wait};
use engine::Engine;
use hooks::HookSetup;
use sources::SourceCommand;

const USAGE: &str = "Usage: asb agent status [--json] | peers [--json] | sources list [--json] | sources get <id|name> [--json] | sources add --file <json-file|-> [--json] | sources update <id|name> --file <json-file|-> [--json] | sources remove <id|name> [--json] | resolve-session <reference> [--source <source-id>] [--json] | open-session <reference> [--wait <seconds>] [--json] | claude-wait | codex-wait | agy-hook <event> | agy-hook install|remove|status [--file <path>] [--json] | mcode-hook install|remove|status [--file <path>] [--data-dir <dir>] [--json] | claude-hook install|remove|status [--config-dir <dir>] [--json] | codex-hook install|remove|status [--codex-home <dir>] [--json]";

/// `error.code` and `error.message`. A text of the engine keeps a lone surrogate.
#[derive(Debug)]
struct Failure {
    /// Empty for none.
    code: Units,
    message: Units,
}

impl Failure {
    fn new(code: &str, message: &str) -> Self {
        Self { code: code.into(), message: message.into() }
    }

    fn usage() -> Self {
        Self::new("usage", USAGE)
    }

    fn into_json(self, default_code: &str) -> Lossless {
        let code = if self.code.is_empty() { default_code.into() } else { self.code };
        object([("code", code.into()), ("message", self.message.into())])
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

/// `{ ok: true, command, ...fields }`
fn success<'a>(command: &str, fields: impl IntoIterator<Item = (&'a str, Lossless)>) -> Lossless {
    object([("ok", Lossless::Bool(true)), ("command", text_of(command))].into_iter().chain(fields))
}

/// `{ ...value, [key]: field }`: an old key keeps its place.
fn set(value: &mut Lossless, key: &str, field: Lossless) {
    if let Lossless::Object(fields) = value {
        fields.insert(key.into(), field);
    }
}

/// `remember_runtime` gets the engine as soon as its token can be in an output.
async fn run(args: &[String], home: &str, remember_runtime: &mut Option<ServiceRuntime>) -> Result<Lossless, Failure> {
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
        Command::Status => Ok(success("status", [("instance", instance)])),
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

fn session_body(reference: &str, source_id: Option<&str>, config_dir: &str) -> Lossless {
    let source_id = source_id.map(|id| ("sourceId", text_of(id)));
    let fields = [Some(("reference", text_of(reference))), source_id, Some(("configDir", text_of(config_dir)))];
    object(fields.into_iter().flatten())
}

/// The reply to `resolve-session` or `open-session`, with no name that another agent cannot use.
async fn session_reply(engine: &Engine<'_>, command: &str, body: &Lossless) -> Result<Lossless, Failure> {
    let options = RequestOptions {
        method: "POST",
        body: Some(body.clone()),
        timeout: Duration::from_secs(15),
        max_bytes: 16 * 1024,
        headers: Vec::new(),
    };
    let mut value = engine.api(&format!("/api/agent/{command}"), options).await?;
    let is_ok = match (value.get("apiVersion"), value.get("ok")) {
        (Some(Lossless::Number(1.0)), Some(Lossless::Bool(is_ok))) => *is_ok,
        _ => return Err(Failure::new("invalid_response", "ASB sent an invalid resolve result.")),
    };
    if !is_ok {
        let text = |key: &str, default: &str| text_in(&value, key).cloned().unwrap_or_else(|| default.into());
        return Err(Failure {
            code: text("code", "invalid_response"),
            message: text("message", "ASB could not resolve the reference."),
        });
    }
    let is_name = |name: &Units| !name.is_empty() && name.len() <= 256 && !has_hidden_letter(name);
    if !text_in(&value, "sendName").is_some_and(is_name)
        && let Lossless::Object(fields) = &mut value
    {
        fields.shift_remove(&Units::from("sendName"));
    }
    Ok(value)
}

/// `/[\p{C}\p{Zl}\p{Zp}]/u`. The header of a peer message has the same rule, and refuses `,`, `[`, and `]` too.
fn has_hidden_letter(name: &Units) -> bool {
    let is_hidden = |letter: char| {
        !matches!(letter, ',' | '[' | ']') && named_peer(Some(&Units::from(&*format!("x{letter}")))).is_none()
    };
    !name.is_well_formed() || name.to_string_lossy().chars().any(is_hidden)
}

async fn resolve_session(engine: &Engine<'_>, body: &Lossless) -> Result<Lossless, Failure> {
    let mut value = session_reply(engine, "resolve-session", body).await?;
    let reference = value.get("identity").and_then(|identity| text_in(identity, "reference"));
    if let Some(reference) = reference.and_then(|text| parse_reference(&text.to_string_lossy()).ok()) {
        set(&mut value, "compactReference", text_of(&reference.compact()));
    }
    set(&mut value, "ok", Lossless::Bool(true));
    set(&mut value, "command", text_of("resolve-session"));
    Ok(value)
}

async fn open_session(engine: &Engine<'_>, body: &Lossless, wait_seconds: u64) -> Result<Lossless, Failure> {
    let mut value = session_reply(engine, "open-session", body).await?;
    if !["live", "opened", "refused"].iter().any(|result| is_text(value.get("result"), result)) {
        return Err(Failure::new("invalid_response", "ASB sent an invalid open result."));
    }
    let start = Instant::now();
    let seconds = if is_text(value.get("result"), "opened") { wait_seconds } else { 0 };
    for second in 1..=seconds {
        let until_poll = Duration::from_secs(second).saturating_sub(start.elapsed());
        if until_poll.is_zero() {
            continue;
        }
        tokio::time::sleep(until_poll).await;
        let resolved = session_reply(engine, "resolve-session", body).await?;
        if let Some(name) = resolved.get("sendName") {
            set(&mut value, "result", text_of("live"));
            set(&mut value, "sendName", name.clone());
            break;
        }
    }
    Ok(value)
}

/// `asb agent`. `args` are the words after it. It gives the exit code.
pub fn main(args: &[String]) -> i32 {
    // 1.26.0 asks for it before each command, when `src/codex-data.mjs` loads.
    let home = home_dir().unwrap_or_else(|error| uncaught("SystemError [ERR_SYSTEM_ERROR]", &error.to_string()));
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let setup: fn(&[String], &HookSetup) -> io::Result<i32> = match words[..] {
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
    setup(&args[1..], &HookSetup::new(&env)).unwrap_or_else(|error| uncaught("Error", &error.to_string()))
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
        object([
            ("ok", Lossless::Bool(false)),
            ("command", text_of(&command)),
            ("error", failure.into_json("agent_error")),
        ])
    });
    let mut output = if args.iter().any(|arg| arg == "--json") {
        stringify_lossless(&result)
    } else {
        text::human(&result).unwrap_or_else(|message| uncaught("TypeError", &message))
    };
    if let Some(runtime) = runtime {
        output = output.replace(&runtime.source_token, "[redacted]");
    }
    let is_ok = result.get("ok").is_some_and(is_truthy);
    if is_ok {
        program::log(&output);
    } else {
        program::log_error(&output);
    }
    let is_open = is_text(result.get("command"), "open-session");
    match (is_ok, text_in(&result, "result").map(Units::to_string_lossy).as_deref()) {
        (true, Some("live")) if is_open => 0,
        (true, Some("opened")) if is_open => 3,
        (true, _) if is_open => 4,
        (true, _) => 0,
        (false, _) if is_text(result.get("error").and_then(|error| error.get("code")), "usage") => 2,
        (false, _) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `make-agent-command.mjs letters`: the code points where the class of 1.26.0 changes. It is true at 0.
    #[test]
    fn a_hidden_letter_is_the_same_as_in_node() {
        let changes: Vec<u32> =
            serde_json::from_str(include_str!("../tests/fixtures/agent-command-letters.json")).unwrap();
        let is_hidden =
            |code: u32| char::from_u32(code).map(|letter| has_hidden_letter(&Units::from(&*letter.to_string())));
        let ends = changes.iter().skip(1).copied().chain([0x11_0000]);
        let mut expected = false;
        assert_eq!(is_hidden(0), Some(true));
        for (start, end) in changes.iter().copied().zip(ends) {
            // Both ends of each range and some letters in it.
            for code in (start..end).step_by(97).chain([end - 1]) {
                assert!(is_hidden(code).is_none_or(|hidden| hidden == expected), "{code:x}");
            }
            expected = !expected;
        }
        assert!(has_hidden_letter(&Units::from(vec![0xd83d])));
    }
}
