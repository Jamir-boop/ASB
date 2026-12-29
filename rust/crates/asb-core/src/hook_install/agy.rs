//! The Antigravity CLI (agy) hook and its window title (`src/agy-hook.mjs`): the key `asb` in the hooks file of agy, and the key `title` in its
//! settings file, with the rules of the Claude Code installer.

use std::fs::DirBuilder;
use std::io::{self, ErrorKind};
use std::path::Path;

use serde_json::json;

use super::{
    HookAction, INSTALLED, INVALID_SETTINGS, JsonFile, NOT_INSTALLED, REMOVED, UNCHANGED, fields_of,
    installed_launcher, phone_hook_launcher, read_json_file, real_path, with_field, write_result,
};
use crate::folder::is_folder;
use crate::js::{Lossless, Units, stringify_lossless};
use crate::path::{self, win32};
use crate::platform::{Env, Platform, env_text, home_dir};
use crate::platform_paths::find_executable;
use crate::runtime_text::uninterrupted;

/// In seconds, as in the file.
const TIMEOUT: u32 = 10;
/// agy never ran for this user.
pub const NO_AGY: &str = "no agy";
/// The entry is there, but it is not the one of this ASB.
pub const CHANGED: &str = "changed";
/// The title belongs to the owner.
pub const OTHER: &str = "other";
const TOOL_MATCHER: &str = "^(ask_question|run_command|edit_file|write_file)$";

/// The reply that changes nothing. For `PreToolUse`, `{}` denies the tool in agy; `ask` keeps agy's own flow.
pub fn neutral_reply(event: &str) -> &'static str {
    if event == "PreToolUse" { r#"{"decision":"ask"}"# } else { "{}" }
}

pub fn agy_home(env: &Env, platform: Platform) -> io::Result<String> {
    let (name, is_absolute): (_, fn(&str) -> bool) =
        if platform.is_windows() { ("USERPROFILE", win32::is_absolute) } else { ("HOME", path::is_absolute) };
    match env_text(env, name) {
        home if is_absolute(home) => Ok(home.to_owned()),
        _ => home_dir(),
    }
}

pub fn agy_hooks_file(home: &str) -> String {
    path::join(&[home, ".gemini", "config", "hooks.json"])
}

pub fn agy_settings_file(home: &str) -> String {
    path::join(&[home, ".gemini", "antigravity-cli", "settings.json"])
}

/// The hook lines can quote this launcher path.
pub fn usable_launcher(launcher: &str, platform: Platform) -> bool {
    let has_no = |bad: &[char]| !launcher.contains(|char: char| char.is_ascii_control() || bad.contains(&char));
    if !platform.is_windows() {
        return path::is_absolute(launcher) && has_no(&['\'']);
    }
    let name = launcher.to_ascii_lowercase();
    win32::is_absolute(launcher)
        && [".cmd", ".bat", ".exe"].iter().any(|end| name.ends_with(end))
        && has_no(&['"', '%'])
}

/// The real path of the installed launcher, empty for none; a path that does not exist stays as it is. On Windows the npm shim is a `.cmd` file, and
/// the real path is not needed.
pub fn agy_launcher(env: &Env, platform: Platform) -> io::Result<String> {
    if platform.is_windows() {
        return phone_hook_launcher(env, platform);
    }
    let launcher = installed_launcher(env);
    if launcher.is_empty() {
        return Ok(String::new());
    }
    Ok(real_path(Path::new(launcher)).map_or_else(|_| launcher.to_owned(), |real| real.to_string_lossy().into_owned()))
}

/// A failed hook (exit 127, exit 1, a timeout) denies `ask_question` in agy, so the shell prints the neutral reply when the client printed nothing.
/// `$( )` prints once: never a second reply after a client that printed and then died.
pub fn agy_hook_line(launcher: &str, event: &str, platform: Platform) -> String {
    let neutral = neutral_reply(event);
    if platform.is_windows() {
        return format!("\"{launcher}\" agent agy-hook {event} 2>nul || echo {neutral}");
    }
    format!(
        "out=$(timeout 5 '{launcher}' agent agy-hook {event} 2>/dev/null); \
         if [ -n \"$out\" ]; then printf '%s' \"$out\"; else printf '%s' '{neutral}'; fi"
    )
}

pub fn agy_hook_entry(launcher: &str, platform: Platform) -> Lossless {
    let hooks =
        |event| json!([{ "type": "command", "command": agy_hook_line(launcher, event, platform), "timeout": TIMEOUT }]);
    json!({
        "SessionStart": hooks("SessionStart"),
        "PreInvocation": hooks("PreInvocation"),
        "Stop": hooks("Stop"),
        "PreToolUse": [{ "matcher": TOOL_MATCHER, "hooks": hooks("PreToolUse") }],
        "PostToolUse": [{ "matcher": TOOL_MATCHER, "hooks": hooks("PostToolUse") }],
    })
    .into()
}

pub fn agy_title_entry(launcher: &str, platform: Platform) -> Lossless {
    let quote = quote(platform);
    json!({ "type": "command", "command": format!("{quote}{launcher}{quote} agent agy-title"), "enabled": true }).into()
}

fn quote(platform: Platform) -> char {
    if platform.is_windows() { '"' } else { '\'' }
}

/// The quoted launcher between `start` and `end`; the rest of the command goes to `end`.
fn launcher_in(command: &str, start: &str, end: impl Fn(&str) -> bool, platform: Platform) -> Option<String> {
    let quote = quote(platform);
    let (launcher, rest) = command.strip_prefix(start)?.strip_prefix(quote)?.split_once(quote)?;
    let is_bad = |char: char| char.is_ascii_control() || platform.is_windows() && char == '%';
    (!launcher.is_empty() && !launcher.contains(is_bad) && end(rest)).then(|| launcher.to_owned())
}

/// The state of the key `name`. Without a launcher (a doctor outside the installed asb), the launcher of the entry itself counts.
fn state_of(
    value: Option<&Lossless>,
    name: &str,
    launcher: &str,
    own_launcher: impl Fn(&Lossless) -> Option<String>,
    entry_of: impl Fn(&str) -> Lossless,
    other: &'static str,
) -> &'static str {
    let Some(entry) = value.and_then(|value| value.get(name)) else { return NOT_INSTALLED };
    let used = if launcher.is_empty() { own_launcher(entry) } else { Some(launcher.to_owned()) };
    let is_ours = |used: String| stringify_lossless(entry) == stringify_lossless(&entry_of(&used));
    if used.is_some_and(is_ours) { INSTALLED } else { other }
}

pub fn agy_hook_state(value: Option<&Lossless>, launcher: &str, platform: Platform) -> &'static str {
    let start = if platform.is_windows() { "" } else { "out=$(timeout 5 " };
    let own_launcher = |entry: &Lossless| {
        let command = first(first_hook(entry.get("SessionStart")?)?)?;
        launcher_in(&command, start, |rest| rest.starts_with(" agent agy-hook "), platform)
    };
    state_of(value, "asb", launcher, own_launcher, |used| agy_hook_entry(used, platform), CHANGED)
}

/// `list[0]`
fn first_hook(list: &Lossless) -> Option<&Lossless> {
    if let Lossless::Array(items) = list { items.first() } else { None }
}

/// The text of `entry.command`.
fn first(entry: &Lossless) -> Option<String> {
    if let Some(Lossless::String(command)) = entry.get("command") { Some(command.to_string_lossy()) } else { None }
}

pub fn agy_title_state(value: Option<&Lossless>, launcher: &str, platform: Platform) -> &'static str {
    let own_launcher = |entry: &Lossless| launcher_in(&first(entry)?, "", |rest| rest == " agent agy-title", platform);
    state_of(value, "title", launcher, own_launcher, |used| agy_title_entry(used, platform), OTHER)
}

pub fn agy_hook_status(file: &str, launcher: &str, platform: Platform) -> &'static str {
    let state = |target: JsonFile| agy_hook_state(target.value(), launcher, platform);
    read_json_file(Path::new(file)).map_or(INVALID_SETTINGS, state)
}

pub fn agy_title_status(file: &str, launcher: &str, platform: Platform) -> &'static str {
    let state = |target: JsonFile| agy_title_state(target.value(), launcher, platform);
    read_json_file(Path::new(file)).map_or(INVALID_SETTINGS, state)
}

/// The folder above the folder of the file (`~/.gemini`) must exist: agy made it. `before_rename` gets the temporary file; it is for tests.
pub fn change_agy_hook(
    action: HookAction,
    file: &str,
    launcher: &str,
    platform: Platform,
    before_rename: &dyn Fn(&Path) -> io::Result<()>,
) -> &'static str {
    let config = path::dirname(file);
    if action == HookAction::Install && !is_folder(path::dirname(config)) {
        return NO_AGY;
    }
    let Some(target) = read_json_file(Path::new(file)) else { return INVALID_SETTINGS };
    let value = target.value();
    let next = match action {
        HookAction::Install if agy_hook_state(value, launcher, platform) == INSTALLED => return UNCHANGED,
        HookAction::Install => with_field(value, "asb", agy_hook_entry(launcher, platform)),
        HookAction::Remove => match without(value, "asb") {
            Some(next) => next,
            None => return NOT_INSTALLED,
        },
    };
    let made_folder = if target.before.is_none() { make_config_folder(config) } else { Ok(()) };
    let written = made_folder.map_err(Into::into).and_then(|()| target.write(&next, before_rename));
    write_result(written, if action == HookAction::Install { INSTALLED } else { REMOVED })
}

/// Only this folder: `~/.gemini` can go away after the check, and ASB never makes it.
fn make_config_folder(config: &str) -> io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match uninterrupted(|| builder.create(config)) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

/// The folder of the file (`~/.gemini/antigravity-cli`) must exist. It never replaces an owner's own title.
pub fn change_agy_title(
    action: HookAction,
    file: &str,
    launcher: &str,
    platform: Platform,
    before_rename: &dyn Fn(&Path) -> io::Result<()>,
) -> &'static str {
    if action == HookAction::Install && !is_folder(path::dirname(file)) {
        return NO_AGY;
    }
    let Some(target) = read_json_file(Path::new(file)) else { return INVALID_SETTINGS };
    let value = target.value();
    let next = match action {
        HookAction::Install => match agy_title_state(value, launcher, platform) {
            INSTALLED => return UNCHANGED,
            OTHER => return OTHER,
            _ => with_field(value, "title", agy_title_entry(launcher, platform)),
        },
        HookAction::Remove => match (agy_title_state(value, "", platform), without(value, "title")) {
            (INSTALLED, Some(next)) => next,
            (state, _) => return state,
        },
    };
    write_result(target.write(&next, before_rename), if action == HookAction::Install { INSTALLED } else { REMOVED })
}

/// The value without the key, when it has it.
fn without(value: Option<&Lossless>, key: &str) -> Option<Lossless> {
    let mut fields = fields_of(value);
    fields.shift_remove(&Units::from(key))?;
    Some(Lossless::Object(fields))
}

/// A line of `asb doctor`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorRow {
    pub id: &'static str,
    pub level: &'static str,
    pub text: String,
}

/// The `Options` lines of `asb doctor` and its advice, read only: a PC without agy and without our keys gets none.
pub fn agy_hook_doctor(env: &Env, platform: Platform) -> io::Result<(Vec<DoctorRow>, Vec<&'static str>)> {
    let is_found = find_executable("agy", platform, env)?.is_some();
    let home = agy_home(env, platform)?;
    let launcher = agy_launcher(env, platform)?;
    let state = agy_hook_status(&agy_hooks_file(&home), &launcher, platform);
    let title_state = agy_title_status(&agy_settings_file(&home), &launcher, platform);
    if !is_found && state == NOT_INSTALLED && title_state == NOT_INSTALLED {
        return Ok((Vec::new(), Vec::new()));
    }
    let level = |state| match state {
        INSTALLED => "ok",
        NOT_INSTALLED => "info",
        _ => "warn",
    };
    let (found_level, found) = if is_found { ("ok", "found") } else { ("info", "not found") };
    let title_level = if title_state == OTHER { "info" } else { level(title_state) };
    let rows = vec![
        DoctorRow { id: "agy", level: found_level, text: format!("agy: {found}") },
        DoctorRow { id: "agy-hook", level: level(state), text: format!("agy hook: {state}") },
        DoctorRow { id: "agy-title", level: title_level, text: format!("agy title: {title_state}") },
    ];
    let needs_install = is_found && state == NOT_INSTALLED;
    let advice = if needs_install { vec!["Install the agy hook:", "  asb agent agy-hook install"] } else { Vec::new() };
    Ok((rows, advice))
}
