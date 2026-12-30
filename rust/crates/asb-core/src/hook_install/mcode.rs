//! The MiniMax Code hooks and its MCP entry of ASB Bridge: entries in the user files `hooks.json` and `mcp.json` of mcode, with
//! the rules of the Claude Code installer.

use std::io;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::agy::{CHANGED, usable_launcher};
use super::{
    CANNOT_WRITE, HookAction, INSTALLED, INVALID_SETTINGS, JsonFile, NOT_INSTALLED, REMOVED, UNCHANGED, fields_of,
    read_json_file, with_field, write_result,
};
use crate::folder::is_folder;
use crate::js::{stringify, truthy};
use crate::path;
use crate::platform::Platform;

/// mcode never ran for this user.
pub const NO_MCODE: &str = "no mcode";
/// The MCP entry belongs to the user.
pub const FOREIGN: &str = "foreign";
const EVENTS: [&str; 7] =
    ["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "Stop", "SessionEnd"];
/// In seconds, as in the file.
const TIMEOUT: u32 = 5;
const SERVER: &str = "asb-bridge";

pub fn mcode_hooks_file(data_dir: &str) -> String {
    path::join(&[data_dir, "hooks.json"])
}

pub fn mcode_mcp_file(data_dir: &str) -> String {
    path::join(&[data_dir, "mcp.json"])
}

fn command_line(launcher: &str, event: &str) -> String {
    format!("'{launcher}' agent mcode-hook {event}")
}

/// On Windows mcode runs `commandWindows` through cmd.exe, which keeps single quotes: that form double-quotes the launcher.
fn windows_line(launcher: &str, event: &str) -> String {
    format!("\"{launcher}\" agent mcode-hook {event}")
}

fn group(event: &str, launcher: &str, platform: Platform) -> Value {
    let mut hook = json!({ "type": "command", "command": command_line(launcher, event) });
    if platform.is_windows() {
        hook["commandWindows"] = windows_line(launcher, event).into();
    }
    hook["timeout"] = TIMEOUT.into();
    json!({ "matcher": "*", "hooks": [hook] })
}

/// A handler that starts `asb agent mcode-hook`, of each launcher.
fn is_own_handler(handler: &Value) -> bool {
    static OWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:^|[\s\u{feff}'"--\u{85}])agent mcode-hook(?:[\s\u{feff}--\u{85}]|$)"#)
            .expect("a constant pattern")
    });
    handler["command"].as_str().is_some_and(|command| OWN.is_match(command))
}

/// `document?.hooks || {}`: mcode's user hooks.json must have a top-level `hooks` object (the flat form is only for plugin hook files).
fn hooks_of(document: Option<&Value>) -> Map<String, Value> {
    fields_of(document.and_then(|document| document.get("hooks")))
}

fn has_own_handler(hooks: &Map<String, Value>) -> bool {
    let groups = hooks.values().filter_map(Value::as_array).flatten();
    groups.filter_map(|group| group["hooks"].as_array()).flatten().any(is_own_handler)
}

/// The hooks without the ones of ASB. As in 1.26.0, an empty group or event of the user goes away too.
fn without_own(hooks: &Map<String, Value>) -> Map<String, Value> {
    let mut result = Map::new();
    for (event, groups) in hooks {
        let Some(list) = groups.as_array() else {
            result.insert(event.clone(), groups.clone());
            continue;
        };
        let kept = list.iter().filter_map(|group| {
            let Some(handlers) = group["hooks"].as_array() else { return Some(group.clone()) };
            let handlers: Vec<_> = handlers.iter().filter(|handler| !is_own_handler(handler)).cloned().collect();
            (!handlers.is_empty()).then(|| with_field(Some(group), "hooks", handlers.into()))
        });
        let kept: Vec<_> = kept.collect();
        if !kept.is_empty() {
            result.insert(event.clone(), kept.into());
        }
    }
    result
}

fn read_hooks_file(file: &str) -> Option<JsonFile> {
    read_json_file(Path::new(file)).filter(|target| target.value().is_none_or(|value| value["hooks"].is_object()))
}

/// With an empty launcher, each launcher counts.
pub fn mcode_hook_status(file: &str, launcher: &str, platform: Platform) -> &'static str {
    let Some(target) = read_hooks_file(file) else { return INVALID_SETTINGS };
    let hooks = hooks_of(target.value());
    if !has_own_handler(&hooks) {
        return NOT_INSTALLED;
    }
    for event in EVENTS {
        let mut own = Vec::new();
        match hooks.get(event) {
            Some(Value::Array(groups)) => {
                for hooks in groups.iter().filter_map(|group| group.get("hooks")) {
                    // `flatMap` also takes one handler that is in no list.
                    let handlers =
                        if let Value::Array(handlers) = hooks { handlers } else { std::slice::from_ref(hooks) };
                    own.extend(handlers.iter().filter(|handler| is_own_handler(handler)));
                }
            }
            // Only an event that all earlier good events lead to is an error, as in 1.26.0.
            Some(groups) if truthy(groups) => return INVALID_SETTINGS,
            _ => {}
        }
        let [handler] = own[..] else { return CHANGED };
        let is_line = |name: &str, line: &dyn Fn(&str) -> String, end: &str| match handler[name].as_str() {
            Some(command) if launcher.is_empty() => command.ends_with(end),
            command => command == Some(&line(launcher)),
        };
        let end = format!("agent mcode-hook {event}");
        if handler["type"] != "command"
            || handler["timeout"].as_f64() != Some(TIMEOUT.into())
            || !is_line("command", &|launcher| command_line(launcher, event), &end)
            || platform.is_windows()
                && !is_line("commandWindows", &|launcher| windows_line(launcher, event), &format!("\" {end}"))
        {
            return CHANGED;
        }
    }
    let is_enabled = target.value().is_some_and(|value| value["enabled"] == true);
    if is_enabled { INSTALLED } else { CHANGED }
}

/// The folder of the file must exist: mcode made it. `before_rename` gets the temporary file; it is for tests.
pub fn change_mcode_hook(
    action: HookAction,
    file: &str,
    launcher: &str,
    platform: Platform,
    before_rename: &dyn Fn(&Path) -> io::Result<()>,
) -> &'static str {
    let is_install = action == HookAction::Install;
    if is_install && (launcher.is_empty() || !usable_launcher(launcher, platform)) {
        return CANNOT_WRITE;
    }
    if is_install && !is_folder(path::dirname(file)) {
        return NO_MCODE;
    }
    let Some(target) = read_hooks_file(file) else { return INVALID_SETTINGS };
    let old = hooks_of(target.value());
    if !is_install && !has_own_handler(&old) {
        return NOT_INSTALLED;
    }
    let mut hooks = without_own(&old);
    if is_install {
        for event in EVENTS {
            let mut groups = hooks.get(event).and_then(Value::as_array).cloned().unwrap_or_default();
            groups.push(group(event, launcher, platform));
            hooks.insert(event.to_owned(), groups.into());
        }
    }
    let mut next = with_field(target.value(), "hooks", hooks.into());
    if is_install {
        // mcode 0.8.9 runs no user hook unless the file has a top-level `"enabled": true`. A remove keeps it for the user's own hooks.
        next = with_field(Some(&next), "enabled", true.into());
        if target.value().is_some_and(|value| stringify(value) == stringify(&next)) {
            return UNCHANGED;
        }
    }
    write_result(target.write(&next, before_rename), if is_install { INSTALLED } else { REMOVED })
}

/// The entry of ASB Bridge in `mcp.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpState {
    Missing,
    /// mcode cannot read the file.
    Invalid,
    /// The entry starts the bundle of this ASB, but not always with the given command.
    Own {
        installed: bool,
    },
    /// The entry has the name of ASB, and starts something else.
    Foreign,
}

/// `server.args` is only the path of the bundle.
fn is_own_server(server: &Value, bundle: &str) -> bool {
    server["args"].as_array().is_some_and(|args| matches!(&args[..], [arg] if arg == bundle))
}

/// With an empty command, each command counts.
pub fn mcode_mcp_status(file: &str, bundle: &str, command: &str) -> McpState {
    let Some(target) = read_json_file(Path::new(file)) else { return McpState::Invalid };
    let servers = target.value().and_then(|value| value.get("mcpServers"));
    match servers.and_then(|servers| servers.get(SERVER)).filter(|server| truthy(server)) {
        None => McpState::Missing,
        Some(server) if is_own_server(server, bundle) => {
            McpState::Own { installed: command.is_empty() || server["command"] == command }
        }
        Some(_) => McpState::Foreign,
    }
}

/// The MCP entry that the user file gets: `command` with the path of the bundle.
#[derive(Clone, Copy, Debug)]
pub struct McpEntry<'a> {
    pub bundle: &'a str,
    pub command: &'a str,
    /// Also changes an entry of the user with this name.
    pub is_forced: bool,
}

pub fn change_mcode_mcp(
    action: HookAction,
    data_dir: &str,
    entry: McpEntry,
    before_rename: &dyn Fn(&Path) -> io::Result<()>,
) -> &'static str {
    let McpEntry { bundle, command, is_forced } = entry;
    let is_install = action == HookAction::Install;
    if is_install && !(is_folder(data_dir) && path::is_absolute(bundle) && path::is_absolute(command)) {
        return CANNOT_WRITE;
    }
    let Some(target) = read_json_file(Path::new(&mcode_mcp_file(data_dir))) else { return INVALID_SETTINGS };
    let old = target.value().and_then(|value| value.get("mcpServers"));
    if old.is_some_and(|servers| !servers.is_object()) {
        return INVALID_SETTINGS;
    }
    let mut servers = fields_of(old);
    let existing = servers.get(SERVER).filter(|server| truthy(server));
    if existing.is_some_and(|server| !is_own_server(server, bundle)) && !is_forced {
        return FOREIGN;
    }
    if is_install {
        servers.insert(SERVER.to_owned(), json!({ "command": command, "args": [bundle], "env": {} }));
    } else if existing.is_some() {
        servers.shift_remove(SERVER);
    } else {
        return NOT_INSTALLED;
    }
    let current = Value::Object(fields_of(target.value()));
    let next = with_field(Some(&current), "mcpServers", servers.into());
    if stringify(&next) == stringify(&current) {
        return UNCHANGED;
    }
    write_result(target.write(&next, before_rename), if is_install { INSTALLED } else { REMOVED })
}
