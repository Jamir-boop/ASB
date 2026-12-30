//! The `asb` commands that the board starts for Preferences and for a lost engine.
//!
//! `program` is the program with its first arguments, for example the path of `asb` from the launcher. An empty one is a board without that path.

use std::time::Duration;

use asb_core::js;
use asb_core::process::{Input, RunEnd, RunError, RunOptions, run_command};
use serde_json::Value;

use crate::logic::cards::address::local_base_url;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};

const FOLLOW_TIMEOUT: Duration = Duration::from_secs(30);

/// The output of a program that ended well. The error has the text for the user, and the output of a program that ended with another code.
/// `noun` names the program in the texts.
fn run(
    program: &[String],
    arguments: &[&str],
    input: Input,
    timeout: Duration,
    noun: &str,
) -> Result<String, (String, String)> {
    let [name, first_arguments @ ..] = program else {
        return Err(("ASB did not get the Node path from its launcher.".into(), String::new()));
    };
    let arguments: Vec<&str> = first_arguments.iter().map(String::as_str).chain(arguments.iter().copied()).collect();
    let options =
        RunOptions { input, timeout: Some(timeout), max_buffer: 65536, windows_hide: true, ..RunOptions::default() };
    let RunError { message, end, exit_code, signal, stdout, stderr } = match run_command(name, &arguments, &options) {
        Ok(output) => return Ok(output.stdout),
        Err(error) => error,
    };
    let text = match end {
        RunEnd::Failed => None,
        RunEnd::TimeLimit => Some(format!("The {noun} did not answer in {} s.", timeout.as_secs())),
        RunEnd::TooMuchOutput => Some(format!("The {noun} response is too large.")),
        RunEnd::NotFound | RunEnd::NotStarted => Some(message),
    };
    if let Some(text) = text {
        return Err((text, String::new()));
    }
    let line = py::first_chars(stderr.lines().next().unwrap_or_default().trim(), 300);
    if !line.is_empty() {
        return Err((line.into(), stdout));
    }
    let code = exit_code.or(signal.map(|signal| -signal)).unwrap_or(-1);
    Err((format!("The {noun} command ended with code {code}."), stdout))
}

/// The engine address in the line of the launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineAddress {
    pub base: String,
    pub token: String,
    /// `None` when the line has no valid one (an older launcher).
    pub pid: Option<u32>,
    /// The program for `cli_json_command` and `follow_engine`, from the field `node`.
    pub program: Option<String>,
}

/// The address in a JSON line of the launcher. A person can also pipe the line with a byte order mark (Windows PowerShell).
pub fn launcher_address(line: &[u8]) -> Result<EngineAddress, String> {
    let value = py::json_of_bytes(line).unwrap_or_default();
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let (Some(url), Some(token)) = (text("url"), text("token")) else {
        return Err("ASB did not get the engine address from its launcher.".into());
    };
    Ok(EngineAddress {
        base: local_base_url(url)?,
        token: token.into(),
        pid: process_id(&value),
        program: text("node").filter(|program| !program.is_empty()).map(str::to_owned),
    })
}

// A larger number is no PID on any system.
fn process_id(value: &Value) -> Option<u32> {
    let pid = value.get("pid").filter(|pid| py::is_int(pid))?.as_u64()?;
    u32::try_from(pid).ok().filter(|pid| *pid > 0)
}

/// What the follow helper found for the engine of this board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowReply {
    Alive,
    Quit,
    Moved { base: String, token: String, pid: u32 },
}

/// The state in the output of [`follow_engine`].
pub fn follow_reply(output: &str) -> Result<FollowReply, String> {
    let value = js::parse(output).unwrap_or_default();
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    match (text("state"), text("url"), text("token"), process_id(&value)) {
        (Some("alive"), ..) => Ok(FollowReply::Alive),
        (Some("quit"), ..) => Ok(FollowReply::Quit),
        (Some("moved"), Some(url), Some(token), Some(pid)) => {
            Ok(FollowReply::Moved { base: local_base_url(url)?, token: token.into(), pid })
        }
        _ => Err("The follow helper sent no valid line.".into()),
    }
}

/// Runs `<program> --follow` once with the line of the old engine (its PID and token) as the input, and gives its output for `follow_reply`.
/// The launcher has ended by now, so the engine discovery and its checks run in this short process.
pub fn follow_engine(program: &[String], request: &str) -> Result<String, String> {
    let request = format!("{request}\n");
    run(program, &["--follow"], Input::Text(&request), FOLLOW_TIMEOUT, "follow helper").map_err(|(text, _)| text)
}

/// Runs `<program> <area> <arguments> --json` and gives its one JSON object. `noun` names the command in the errors.
///
/// A reply can hold a secret (a URL): nothing here shows, logs, or puts it in an error. A failed command gives its one stderr line as the
/// error, unless `json_on_error` is true and its stdout is a JSON object: that object is the result.
pub fn cli_json_command(
    program: &[String],
    area: &str,
    arguments: &[&str],
    timeout: Duration,
    noun: &str,
    json_on_error: bool,
) -> Result<Row, String> {
    let arguments: Vec<&str> = [area].iter().chain(arguments).chain(&["--json"]).copied().collect();
    let object = |output: &str| match js::parse(output) {
        Ok(Value::Object(row)) => Some(row),
        _ => None,
    };
    match run(program, &arguments, Input::Empty, timeout, noun) {
        Ok(output) => object(&output).ok_or_else(|| format!("The {noun} response is not valid.")),
        Err((text, output)) => object(&output).filter(|_| json_on_error).ok_or(text),
    }
}

/// The time limit of `asb connector <arguments>`.
pub fn connector_timeout(arguments: &[&str]) -> Duration {
    // The CLI gives an install step up to 600 s and `tailscale funnel off` up to 30 s after its status reads.
    Duration::from_secs(match arguments {
        ["tunnel", "setup", ..] => 600,
        ["tunnel", "stop", ..] => 45,
        ["check", ..] => 15,
        _ => 10,
    })
}

/// Runs `asb connector <arguments> --json`.
pub fn connector_command(program: &[String], arguments: &[&str]) -> Result<Row, String> {
    cli_json_command(program, "connector", arguments, connector_timeout(arguments), "connector", false)
}

/// Runs `asb features <arguments> --json`. A command that fails still gives its object when it has one: the result of add or remove holds the
/// detail of the failure.
pub fn features_command(program: &[String], arguments: &[&str]) -> Result<Row, String> {
    cli_json_command(program, "features", arguments, Duration::from_secs(60), "features", true)
}

pub const FEATURE_STATES: [(&str, &str); 4] =
    [("on", "On"), ("partial", "Partly on"), ("off", "Off"), ("unavailable", "Not available")];

/// True only for the reply of `asb features list --json`: the id, name, state, detail, page, and switch of each feature.
pub fn features_valid(reply: &Row) -> bool {
    let is_feature = |item: &Value| {
        let Some(item) = item.as_object() else { return false };
        ["id", "name", "detail"].iter().all(|key| item.get(*key).is_some_and(Value::is_string))
            && FEATURE_STATES.iter().any(|(state, _)| *state == item.text("state"))
            && item.get("switch").is_some_and(Value::is_boolean)
            && item.get("page").is_some_and(|page| {
                page.is_null() || matches!(page.as_str(), Some("phone" | "ai-accounts" | "profiles" | "machines"))
            })
    };
    let Some(items) = reply.get("features").and_then(Value::as_array) else { return false };
    let has_double = |(index, item): (usize, &Value)| items[..index].iter().any(|other| other["id"] == item["id"]);
    items.iter().all(is_feature) && !items.iter().enumerate().any(has_double)
}
