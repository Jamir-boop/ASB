//! The shared installer of a `PermissionRequest` hook in the JSON settings file of an app (`src/claude-hook.mjs`): the entry, its state, and the
//! launcher that the entry starts. `claude` and `codex` have the two entries. `agy` and `mcode` have their own entries, and use the same reader and
//! writer of the user file (`JsonFile`).
//!
//! The installers never print, log, or return the content of a settings file.

pub mod agy;
pub mod claude;
pub mod codex;
pub mod mcode;

use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde_json::json;

use crate::js::{self, Lossless, Units};
use crate::path;
use crate::platform::{Env, Platform, env_text, home_dir};
use crate::platform_paths::{env_path, find_executable_in};
use crate::process::error_code;
use crate::runtime_text::{read_text, uninterrupted};
use crate::safe_file::{WriteTargetError, write_target};
use crate::sources::{AppSource, AppSourceRegistry, RegistryOptions};

pub const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;

pub const INSTALLED: &str = "installed";
pub const NOT_INSTALLED: &str = "not installed";
/// The entry from before phone approvals.
pub const QUESTIONS_ONLY: &str = "installed (questions only)";
pub const OTHER_LAUNCHER: &str = "other launcher";
pub const NOT_FOUND: &str = "not found";
pub const INVALID_SETTINGS: &str = "invalid settings";
pub const SETTINGS_CHANGED: &str = "settings changed";
pub const CANNOT_WRITE: &str = "cannot write";
pub const REMOVED: &str = "removed";
pub const UNCHANGED: &str = "unchanged";

/// The state of a profile, or the result of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookResult {
    pub dir: String,
    pub state: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookAction {
    Install,
    Remove,
}

/// The launcher of the running installation (`ASB_INSTALLED_LAUNCHER`); empty for none.
pub fn installed_launcher(env: &Env) -> &str {
    Some(env_text(env, "ASB_INSTALLED_LAUNCHER")).filter(|launcher| path::is_absolute(launcher)).unwrap_or("")
}

fn hook_home(env: &Env, platform: Platform) -> io::Result<String> {
    match env_text(env, if platform.is_windows() { "USERPROFILE" } else { "HOME" }) {
        home if path::is_absolute(home) => Ok(home.to_owned()),
        _ => home_dir(),
    }
}

/// The launcher for the hook entries; empty for none.
///
/// On Windows, a copy of the environment with the key `Path` has a search path here (`env_path`). In 1.26.0 only `process.env` had one.
pub fn phone_hook_launcher(env: &Env, platform: Platform) -> io::Result<String> {
    if !platform.is_windows() {
        return Ok(installed_launcher(env).to_owned());
    }
    let configured = env_text(env, "ASB_INSTALLED_LAUNCHER");
    let name = configured.to_ascii_lowercase();
    if path::win32::is_absolute(configured) && [".cmd", ".bat", ".exe"].iter().any(|end| name.ends_with(end)) {
        return Ok(configured.to_owned());
    }
    let roaming = match env_text(env, "APPDATA") {
        folder if path::is_absolute(folder) => folder.to_owned(),
        _ => path::join(&[&hook_home(env, platform)?, "AppData", "Roaming"]),
    };
    // The tray engine can start with a shorter PATH than the terminal. Try the npm user prefix first.
    let shim = path::join(&[&roaming, "npm", "asb.cmd"]);
    if uninterrupted(|| fs::metadata(&shim)).is_ok_and(|info| info.is_file()) {
        return Ok(shim);
    }
    let folders: Vec<_> = env_path(env, platform).split(';').filter(|folder| path::is_absolute(folder)).collect();
    if folders.is_empty() {
        return Ok(String::new());
    }
    let found = find_executable_in("asb", platform, ".CMD", &folders.join(";"), &path::current_dir()?)?;
    Ok(found.unwrap_or_default())
}

/// A folder below the home folder in `~` form, for text output.
pub fn home_form(folder: &str, home: &str) -> String {
    match folder.strip_prefix(home) {
        Some("") => "~".to_owned(),
        Some(rest) if rest.starts_with(path::SEP) => format!("~{rest}"),
        _ => folder.to_owned(),
    }
}

/// The hook command runs through a shell, so a launcher path with shell characters must be quoted.
fn shell_quote(word: &str) -> String {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte);
    if !word.is_empty() && word.bytes().all(is_plain) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// The targets of the saved ASB app sources (`claude::hook_targets` or `codex::hook_targets`), read only (no ChatGPT Personal discovery).
pub fn read_hook_targets(
    env: &Env,
    platform: Platform,
    targets: fn(&[AppSource]) -> Vec<String>,
) -> io::Result<Vec<String>> {
    let mut options = RegistryOptions::new(&hook_home(env, platform)?, env, platform);
    options.discover_personal = false;
    Ok(targets(&AppSourceRegistry::new(&options)?.read()))
}

/// An absolute path in the form of `path.resolve`. Only an absolute path comes here, so the process folder does not count off Windows.
fn resolved(folder: &str) -> String {
    path::resolve_here(folder).unwrap_or_else(|_| folder.to_owned())
}

fn is_object(value: &Lossless) -> bool {
    matches!(value, Lossless::Object(_))
}

fn is_text(value: Option<&Lossless>, wanted: &str) -> bool {
    matches!(value, Some(Lossless::String(text)) if *text == Units::from(wanted))
}

/// `value.hooks.PermissionRequest` of valid settings; empty when it is absent.
fn permission_requests(value: Option<&Lossless>) -> &[Lossless] {
    match value.and_then(|value| value.get("hooks")).and_then(|hooks| hooks.get("PermissionRequest")) {
        Some(Lossless::Array(items)) => items,
        _ => &[],
    }
}

/// The settings file of one profile.
struct Target {
    /// The same for two profiles with one real file.
    key: PathBuf,
    /// The real file.
    file: PathBuf,
    /// The metadata and the value of the file at the read; `None` for no file.
    before: Option<(Metadata, Lossless)>,
}

/// `Err` has the state of a profile that cannot change.
fn read_target(folder: &str, file_name: &str) -> Result<Target, &'static str> {
    if !uninterrupted(|| fs::metadata(folder)).is_ok_and(|info| info.is_dir()) {
        return Err(NOT_FOUND);
    }
    let link = Path::new(folder).join(file_name);
    if let Err(error) = uninterrupted(|| fs::symlink_metadata(&link)) {
        if error_code(&error) != "ENOENT" {
            return Err(INVALID_SETTINGS);
        }
        let real = real_path(Path::new(folder)).unwrap_or_else(|_| folder.into());
        return Ok(Target { key: real.join(file_name), file: link, before: None });
    }
    read_settings(&link).ok_or(INVALID_SETTINGS)
}

/// `fs.realpath` gives a text, so a real path that is not UTF-8 names a file that does not exist.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    uninterrupted(|| fs::canonicalize(path)).map(|real| real.to_string_lossy().into_owned().into())
}

fn read_settings(link: &Path) -> Option<Target> {
    let JsonFile { file, before } = read_json_file(link)?;
    let (info, value) = before?;
    let hooks = value.get("hooks");
    let requests = hooks.and_then(|hooks| hooks.get("PermissionRequest"));
    let is_valid = hooks.is_none_or(is_object) && requests.is_none_or(|list| matches!(list, Lossless::Array(_)));
    is_valid.then(|| Target { key: file.clone(), file, before: Some((info, value)) })
}

/// A JSON file of the user that has an object.
struct JsonFile {
    /// The real file.
    file: PathBuf,
    /// The metadata and the value of the file at the read; `None` for no file.
    before: Option<(Metadata, Lossless)>,
}

/// `None` for a file that ASB does not change: no regular file, too large, no JSON object, or a dangling link.
fn read_json_file(link: &Path) -> Option<JsonFile> {
    if let Err(error) = uninterrupted(|| fs::symlink_metadata(link)) {
        return (error_code(&error) == "ENOENT").then(|| JsonFile { file: link.into(), before: None });
    }
    // A dangling link fails here: no write.
    let file = real_path(link).ok()?;
    let info = uninterrupted(|| fs::metadata(&file)).ok()?;
    if !info.is_file() || info.len() > MAX_SETTINGS_BYTES {
        return None;
    }
    let value = js::parse_lossless(&read_text(&file).ok()?).ok()?;
    is_object(&value).then(|| JsonFile { file, before: Some((info, value)) })
}

impl JsonFile {
    fn value(&self) -> Option<&Lossless> {
        self.before.as_ref().map(|(_, value)| value)
    }

    fn write(&self, next: &Lossless, before_rename: &dyn Fn(&Path) -> io::Result<()>) -> Result<(), WriteTargetError> {
        write_target(&self.file, self.before.as_ref().map(|(info, _)| info), next, before_rename)
    }
}

/// A failed write gives only its result, never the error text.
fn write_result(written: Result<(), WriteTargetError>, done: &'static str) -> &'static str {
    match written {
        Ok(()) => done,
        Err(WriteTargetError::Changed) => SETTINGS_CHANGED,
        Err(WriteTargetError::Io(_)) => CANNOT_WRITE,
    }
}

/// The ASB entry in the `PermissionRequest` hooks of one app (`permissionRequestHook`).
#[derive(Debug)]
pub struct PermissionRequestHook {
    file_name: &'static str,
    matcher: &'static str,
    /// In seconds, as in the file.
    pub timeout: u32,
    /// The end of each command of ASB.
    suffix: &'static str,
    /// The matcher of the older entry that only answers questions.
    questions_matcher: Option<&'static str>,
    /// The app runs the command in PowerShell on Windows, and not in cmd.exe.
    has_powershell: bool,
}

impl PermissionRequestHook {
    /// The fields that only the entry for Windows has.
    fn hook_fields(&self, platform: Platform) -> &'static [(&'static str, &'static str)] {
        if platform.is_windows() && self.has_powershell {
            &[("shell", "powershell"), ("onFailure", "continue")]
        } else {
            &[]
        }
    }

    pub fn hook_command(&self, launcher: &str, platform: Platform) -> String {
        let suffix = self.suffix;
        if !platform.is_windows() {
            return format!("{}{suffix}", shell_quote(launcher));
        }
        // Claude's shell-form hooks support PowerShell. The upstream Codex runner wraps the cmd.exe /C line in outer quotes.
        if !self.has_powershell {
            return format!("\"{launcher}\"{suffix}");
        }
        let mut command = String::from("& '");
        for char in launcher.chars() {
            command.push(char);
            // PowerShell takes each of these as a single quote.
            if matches!(char, '\'' | '‘' | '’' | '‚' | '‛') {
                command.push(char);
            }
        }
        format!("{command}'{suffix}")
    }

    fn is_ours(&self, hook: &Lossless) -> bool {
        let ends = |command: &Units| {
            let suffix = Units::from(self.suffix);
            command.as_slice().ends_with(suffix.as_slice())
        };
        is_text(hook.get("type"), "command")
            && matches!(hook.get("command"), Some(Lossless::String(text)) if ends(text))
    }

    /// The hooks of an item that has one of ours.
    fn hooks_with_ours<'a>(&self, item: &'a Lossless) -> Option<&'a [Lossless]> {
        match item.get("hooks") {
            Some(Lossless::Array(hooks)) if hooks.iter().any(|hook| self.is_ours(hook)) => Some(hooks),
            _ => None,
        }
    }

    /// The state of the settings; `None` for no file. With an empty command, each launcher counts.
    pub fn hook_state(&self, value: Option<&Lossless>, command: &str, platform: Platform) -> &'static str {
        let items = permission_requests(value).iter();
        let mut found = items.flat_map(|item| {
            let hooks = self.hooks_with_ours(item).unwrap_or_default().iter();
            hooks.filter(|hook| self.is_ours(hook)).map(|hook| (hook, item.get("matcher")))
        });
        let Some((hook, matcher)) = found.next() else { return NOT_INSTALLED };
        let has_windows_fields = || {
            let fields = self.hook_fields(platform);
            fields.is_empty()
                || (hook.get("args").is_none() && fields.iter().all(|(key, wanted)| is_text(hook.get(key), wanted)))
        };
        if found.next().is_some()
            || hook.get("timeout") != Some(&Lossless::Number(self.timeout.into()))
            || !(command.is_empty() || is_text(hook.get("command"), command))
            || !has_windows_fields()
        {
            return OTHER_LAUNCHER;
        }
        if is_text(matcher, self.matcher) {
            INSTALLED
        } else if self.questions_matcher.is_some_and(|wanted| is_text(matcher, wanted)) {
            QUESTIONS_ONLY
        } else {
            OTHER_LAUNCHER
        }
    }

    /// The items without our hooks, and the place of the first one; `None` when there is none. An item goes only when removing our hook makes its list
    /// empty.
    fn without_ours(&self, value: Option<&Lossless>) -> Option<(Vec<Lossless>, usize)> {
        let mut next = Vec::new();
        let mut at = None;
        for item in permission_requests(value) {
            let Some(hooks) = self.hooks_with_ours(item) else {
                next.push(item.clone());
                continue;
            };
            at.get_or_insert(next.len());
            let kept: Vec<_> = hooks.iter().filter(|hook| !self.is_ours(hook)).cloned().collect();
            if !kept.is_empty() {
                next.push(with_field(Some(item), "hooks", Lossless::Array(kept)));
            }
        }
        Some((next, at?))
    }

    /// The settings with one entry of ours, in the place of the first old one.
    pub fn installed_value(&self, value: Option<&Lossless>, command: &str, platform: Platform) -> Lossless {
        let mut hook = json!({ "type": "command", "command": command, "timeout": self.timeout });
        if let Some(hook) = hook.as_object_mut() {
            hook.extend(self.hook_fields(platform).iter().map(|(key, field)| ((*key).to_owned(), json!(field))));
        }
        let entry = json!({ "matcher": self.matcher, "hooks": [hook] }).into();
        let (mut list, at) = self.without_ours(value).unwrap_or_else(|| {
            let list = permission_requests(value);
            (list.to_vec(), list.len())
        });
        list.insert(at, entry);
        let hooks = value.and_then(|value| value.get("hooks"));
        with_field(value, "hooks", with_field(hooks, "PermissionRequest", Lossless::Array(list)))
    }

    /// The settings without our entries; `None` when there is none.
    pub fn removed_value(&self, value: Option<&Lossless>) -> Option<Lossless> {
        let (list, _) = self.without_ours(value)?;
        let mut hooks = fields_of(value.and_then(|value| value.get("hooks")));
        if list.is_empty() {
            hooks.shift_remove(&Units::from("PermissionRequest"));
        } else {
            hooks.insert(Units::from("PermissionRequest"), Lossless::Array(list));
        }
        let mut next = fields_of(value);
        if hooks.is_empty() {
            next.shift_remove(&Units::from("hooks"));
        } else {
            next.insert(Units::from("hooks"), Lossless::Object(hooks));
        }
        Some(Lossless::Object(next))
    }

    /// The state of each profile. With an empty launcher, each launcher counts.
    pub fn status(&self, folders: &[String], launcher: &str, platform: Platform) -> Vec<HookResult> {
        let command = if launcher.is_empty() { String::new() } else { self.hook_command(launcher, platform) };
        let state = |folder: &String| match read_target(folder, self.file_name) {
            Ok(target) => self.hook_state(target.before.as_ref().map(|(_, value)| value), &command, platform),
            Err(state) => state,
        };
        folders.iter().map(|folder| HookResult { dir: folder.clone(), state: state(folder) }).collect()
    }

    /// Adds or removes the entry in each profile. Profiles that share one real file get one write and the same result. `before_rename` gets each
    /// temporary file; it is for tests.
    pub fn change(
        &self,
        action: HookAction,
        folders: &[String],
        launcher: &str,
        platform: Platform,
        before_rename: &dyn Fn(&Path) -> io::Result<()>,
    ) -> Vec<HookResult> {
        let command = self.hook_command(launcher, platform);
        // All reads come before the first write.
        let targets: Vec<_> = folders.iter().map(|folder| (folder, read_target(folder, self.file_name))).collect();
        let mut done = HashMap::new();
        let results = targets.into_iter().map(|(folder, target)| {
            let state = target.map_or_else(
                |state| state,
                |Target { key, file, before }| {
                    *done
                        .entry(key)
                        .or_insert_with(|| self.change_one(action, &file, before, &command, platform, before_rename))
                },
            );
            HookResult { dir: folder.clone(), state }
        });
        results.collect()
    }

    fn change_one(
        &self,
        action: HookAction,
        file: &Path,
        before: Option<(Metadata, Lossless)>,
        command: &str,
        platform: Platform,
        before_rename: &dyn Fn(&Path) -> io::Result<()>,
    ) -> &'static str {
        let value = before.as_ref().map(|(_, value)| value);
        let (next, result) = match action {
            HookAction::Install if self.hook_state(value, command, platform) == INSTALLED => return UNCHANGED,
            HookAction::Install => (self.installed_value(value, command, platform), INSTALLED),
            HookAction::Remove => match self.removed_value(value) {
                Some(next) => (next, REMOVED),
                None => return NOT_INSTALLED,
            },
        };
        write_result(write_target(file, before.as_ref().map(|(info, _)| info), &next, before_rename), result)
    }
}

/// `{ ...value }`
fn fields_of(value: Option<&Lossless>) -> IndexMap<Units, Lossless> {
    match value {
        Some(Lossless::Object(fields)) => fields.clone(),
        _ => IndexMap::new(),
    }
}

/// `{ ...value, [key]: field }`: an old key keeps its place.
fn with_field(value: Option<&Lossless>, key: &str, field: Lossless) -> Lossless {
    let mut fields = fields_of(value);
    fields.insert(Units::from(key), field);
    Lossless::Object(fields)
}
