//! The MiniMax Code hooks and its MCP entry of ASB Bridge (`src/mcode-hook.mjs`): entries in the user files `hooks.json` and `mcp.json` of mcode, with
//! the rules of the Claude Code installer.

use std::io;
use std::path::Path;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::json;

use super::agy::{CHANGED, usable_launcher};
use super::{
    CANNOT_WRITE, HookAction, INSTALLED, INVALID_SETTINGS, JsonFile, NOT_INSTALLED, REMOVED, UNCHANGED, fields_of,
    is_object, is_text, read_json_file, with_field, write_result,
};
use crate::folder::is_folder;
use crate::js::{Lossless, Units, stringify_lossless};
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

fn group(event: &str, launcher: &str, platform: Platform) -> Lossless {
    let mut hook = IndexMap::from([
        (Units::from("type"), Lossless::String("command".into())),
        ("command".into(), Lossless::String((&*command_line(launcher, event)).into())),
    ]);
    if platform.is_windows() {
        hook.insert("commandWindows".into(), Lossless::String((&*windows_line(launcher, event)).into()));
    }
    hook.insert("timeout".into(), Lossless::Number(TIMEOUT.into()));
    with_field(Some(&json!({ "matcher": "*" }).into()), "hooks", Lossless::Array(vec![Lossless::Object(hook)]))
}

/// A handler that starts `asb agent mcode-hook`, of each launcher.
fn is_own_handler(handler: &Lossless) -> bool {
    static OWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:^|[\s\u{feff}'"--\u{85}])agent mcode-hook(?:[\s\u{feff}--\u{85}]|$)"#)
            .expect("a constant pattern")
    });
    matches!(handler.get("command"), Some(Lossless::String(command)) if OWN.is_match(&command.to_string_lossy()))
}

/// `document?.hooks || {}`: mcode's user hooks.json must have a top-level `hooks` object (the flat form is only for plugin hook files).
fn hooks_of(document: Option<&Lossless>) -> IndexMap<Units, Lossless> {
    fields_of(document.and_then(|document| document.get("hooks")))
}

/// The handlers of a hook group that has a list of them.
fn handlers_of(group: &Lossless) -> Option<&Vec<Lossless>> {
    if let Some(Lossless::Array(handlers)) = group.get("hooks") { Some(handlers) } else { None }
}

fn has_own_handler(hooks: &IndexMap<Units, Lossless>) -> bool {
    let groups =
        hooks.values().filter_map(|groups| if let Lossless::Array(groups) = groups { Some(groups) } else { None });
    groups.flatten().filter_map(handlers_of).flatten().any(is_own_handler)
}

/// The hooks without the ones of ASB. As in 1.26.0, an empty group or event of the user goes away too.
fn without_own(hooks: &IndexMap<Units, Lossless>) -> IndexMap<Units, Lossless> {
    let mut result = IndexMap::new();
    // JavaScript takes this key as the prototype of the new object, which has no text.
    for (event, groups) in hooks.iter().filter(|(event, _)| **event != Units::from("__proto__")) {
        let Lossless::Array(groups) = groups else {
            result.insert(event.clone(), groups.clone());
            continue;
        };
        let kept = groups.iter().filter_map(|group| {
            let Some(handlers) = handlers_of(group) else { return Some(group.clone()) };
            let handlers: Vec<_> = handlers.iter().filter(|handler| !is_own_handler(handler)).cloned().collect();
            (!handlers.is_empty()).then(|| with_field(Some(group), "hooks", Lossless::Array(handlers)))
        });
        let kept: Vec<_> = kept.collect();
        if !kept.is_empty() {
            result.insert(event.clone(), Lossless::Array(kept));
        }
    }
    result
}

fn read_hooks_file(file: &str) -> Option<JsonFile> {
    read_json_file(Path::new(file))
        .filter(|target| target.value().is_none_or(|value| value.get("hooks").is_some_and(is_object)))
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
        match hooks.get(&Units::from(event)) {
            Some(Lossless::Array(groups)) => {
                for hooks in groups.iter().filter_map(|group| group.get("hooks")) {
                    // `flatMap` also takes one handler that is in no list.
                    let handlers =
                        if let Lossless::Array(handlers) = hooks { handlers } else { std::slice::from_ref(hooks) };
                    own.extend(handlers.iter().filter(|handler| is_own_handler(handler)));
                }
            }
            // Only an event that all earlier good events lead to is an error, as in 1.26.0.
            Some(groups) if is_truthy(groups) => return INVALID_SETTINGS,
            _ => {}
        }
        let [handler] = own[..] else { return CHANGED };
        let is_line = |name: &str, line: &dyn Fn(&str) -> String, end: &str| match handler.get(name) {
            Some(Lossless::String(command)) if launcher.is_empty() => {
                command.as_slice().ends_with(Units::from(end).as_slice())
            }
            command => is_text(command, &line(launcher)),
        };
        let end = format!("agent mcode-hook {event}");
        if !is_text(handler.get("type"), "command")
            || handler.get("timeout") != Some(&Lossless::Number(TIMEOUT.into()))
            || !is_line("command", &|launcher| command_line(launcher, event), &end)
            || platform.is_windows()
                && !is_line("commandWindows", &|launcher| windows_line(launcher, event), &format!("\" {end}"))
        {
            return CHANGED;
        }
    }
    let is_enabled = target.value().and_then(|value| value.get("enabled")) == Some(&Lossless::Bool(true));
    if is_enabled { INSTALLED } else { CHANGED }
}

fn is_truthy(value: &Lossless) -> bool {
    match value {
        Lossless::Null => false,
        Lossless::Bool(value) => *value,
        Lossless::Number(value) => *value != 0.0 && !value.is_nan(),
        Lossless::String(text) => !text.is_empty(),
        Lossless::Array(_) | Lossless::Object(_) => true,
    }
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
            let mut groups = match hooks.get(&Units::from(event)) {
                Some(Lossless::Array(groups)) => groups.clone(),
                _ => Vec::new(),
            };
            groups.push(group(event, launcher, platform));
            hooks.insert(event.into(), Lossless::Array(groups));
        }
    }
    let mut next = with_field(target.value(), "hooks", Lossless::Object(hooks));
    if is_install {
        // mcode 0.8.9 runs no user hook unless the file has a top-level `"enabled": true`. A remove keeps it for the user's own hooks.
        next = with_field(Some(&next), "enabled", Lossless::Bool(true));
        if target.value().is_some_and(|value| stringify_lossless(value) == stringify_lossless(&next)) {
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
fn is_own_server(server: &Lossless, bundle: &str) -> bool {
    matches!(server.get("args"), Some(Lossless::Array(args)) if matches!(&args[..], [arg] if is_text(Some(arg), bundle)))
}

/// With an empty command, each command counts.
pub fn mcode_mcp_status(file: &str, bundle: &str, command: &str) -> McpState {
    let Some(target) = read_json_file(Path::new(file)) else { return McpState::Invalid };
    let servers = target.value().and_then(|value| value.get("mcpServers"));
    match servers.and_then(|servers| servers.get(SERVER)).filter(|server| is_truthy(server)) {
        None => McpState::Missing,
        Some(server) if is_own_server(server, bundle) => {
            McpState::Own { installed: command.is_empty() || is_text(server.get("command"), command) }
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
    if old.is_some_and(|servers| !is_object(servers)) {
        return INVALID_SETTINGS;
    }
    let mut servers = fields_of(old);
    let name = Units::from(SERVER);
    let existing = servers.get(&name).filter(|server| is_truthy(server));
    if existing.is_some_and(|server| !is_own_server(server, bundle)) && !is_forced {
        return FOREIGN;
    }
    if is_install {
        servers.insert(name, json!({ "command": command, "args": [bundle], "env": {} }).into());
    } else if existing.is_some() {
        servers.shift_remove(&name);
    } else {
        return NOT_INSTALLED;
    }
    let current = Lossless::Object(fields_of(target.value()));
    let next = with_field(Some(&current), "mcpServers", Lossless::Object(servers));
    if stringify_lossless(&next) == stringify_lossless(&current) {
        return UNCHANGED;
    }
    write_result(target.write(&next, before_rename), if is_install { INSTALLED } else { REMOVED })
}
