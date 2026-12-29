//! The rules of the profile dialog: the request body of its form, and the values that decide if the profile changed outside it.

use asb_core::platform::Platform;
use serde_json::{Map, Value, json};

use super::SOURCE_PROVIDERS;
use crate::logic::colors::validate_source_color;
use crate::logic::layout_file::{is_windows_absolute, windows_path_text};
use crate::logic::py;
use crate::logic::row::Row;

/// How Claude in a profile reaches Claude sessions on other machines (`remoteClaude`, plan 9.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteClaude {
    pub name: &'static str,
    pub title: &'static str,
    pub note: &'static str,
}

pub const REMOTE_CLAUDE: [RemoteClaude; 3] = [
    RemoteClaude {
        name: "auto",
        title: "Automatic",
        note: "Claude in this profile reaches Claude sessions on other machines through ASB, unless both machines use Claude Remote Control.",
    },
    RemoteClaude {
        name: "bridge",
        title: "Through ASB",
        note: "Claude in this profile always reaches Claude sessions on other machines through ASB.",
    },
    RemoteClaude {
        name: "native",
        title: "Claude Remote Control only",
        note: "ASB does not add Claude sessions of other machines to this profile. Codex tasks of other machines stay.",
    },
];
/// The names and the colors of the swatches; the first color is the default.
pub const SOURCE_COLOR_PRESETS: [(&str, &str); 5] =
    [("Slate blue", "#8296b4"), ("Clay", "#b28f80"), ("Plum", "#a28caa"), ("Sage", "#899e91"), ("Ochre", "#ae9c78")];
pub const PROFILE_CONFLICT: &str = "This profile changed outside this dialog. Your edits are kept. Select Cancel, open the profile again, then edit and save.";

/// The fields of the profile form. `None` is a field that the form does not send.
#[derive(Clone, Copy, Debug, Default)]
pub struct SourceForm<'a> {
    pub provider: &'a str,
    pub name: &'a str,
    pub data_dir: &'a str,
    pub launcher: &'a str,
    pub enabled: bool,
    /// The ID of an existing profile
    pub identity: &'a str,
    pub projects_dir: &'a str,
    pub color: Option<&'a str>,
    pub show_marker: Option<bool>,
    pub remote_claude: Option<&'a str>,
}

fn has_control_character(text: &str) -> bool {
    text.chars().any(|char| matches!(char, '\0'..='\u{1f}' | '\u{7f}'))
}

/// `[a-z0-9][a-z0-9-]{0,79}`
fn is_source_id(text: &str) -> bool {
    let is_alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    (1..=80).contains(&text.len())
        && !text.starts_with('-')
        && text.bytes().all(|byte| is_alphanumeric(byte) || byte == b'-')
}

/// The body of the request that saves a profile, or the first error. `home_of` is `user_home`.
pub fn source_form_body(
    form: &SourceForm,
    platform: Platform,
    home_of: impl Fn(&str) -> Option<String>,
) -> Result<Value, String> {
    let provider = form.provider;
    // Only the default OpenCode, Antigravity CLI, Pi, and MiniMax Code sources exist; new sources stay Codex or Claude.
    let is_fixed = matches!(provider, "opencode" | "antigravity" | "pi" | "mcode") && form.identity == provider;
    if !SOURCE_PROVIDERS.contains(&provider) && !is_fixed {
        return Err("Choose an app and its Enabled setting.".into());
    }
    let name = py::strip(form.name);
    if name.is_empty() || py::char_len(form.name) > 80 || has_control_character(form.name) {
        return Err("Name must have 1–80 characters with no control characters.".into());
    }
    if !form.identity.is_empty() && !is_source_id(form.identity) {
        return Err("The profile ID is not valid. Refresh the list.".into());
    }
    let mut source = Map::new();
    let mut add = |key: &str, value: Value| source.insert(key.into(), value);
    add("provider", provider.into());
    add("label", name.into());
    add("enabled", form.enabled.into());
    let is_claude = provider == "claude-desktop-code";
    let folder = |title: &str, value: &str| -> Result<Option<String>, String> {
        if has_control_character(value) {
            return Err(format!("{title} must have no control characters."));
        }
        let path = expand_user(py::strip(value), platform, &home_of);
        let is_absolute = is_absolute(&path, platform);
        match path {
            _ if is_absolute => Ok(Some(path)),
            path if path.is_empty() && title != "Session folder" => Ok(None),
            _ => Err(format!("{title} must be an absolute local path. You can use ~/.")),
        }
    };
    if let Some(data_dir) = folder("Session folder", form.data_dir)? {
        add("dataDir", data_dir.into());
    }
    add("launcher", folder("Open with", form.launcher)?.unwrap_or_default().into());
    if is_claude && let Some(projects_dir) = folder("Transcript folder", form.projects_dir)? {
        add("projectsDir", projects_dir.into());
    }
    if !form.identity.is_empty() {
        add("id", form.identity.into());
    }
    if let Some(color) = form.color {
        add("color", validate_source_color(&color.into())?.into());
    }
    if let Some(show_marker) = form.show_marker {
        add("showMarker", show_marker.into());
    }
    // Only Claude sources have this setting; the server refuses it for the others.
    if is_claude && let Some(remote_claude) = form.remote_claude {
        if !REMOTE_CLAUDE.iter().any(|choice| choice.name == remote_claude) {
            return Err("Remote Claude sessions must be Automatic, Through ASB, or Claude Remote Control only.".into());
        }
        add("remoteClaude", remote_claude.into());
    }
    Ok(json!({ "source": source }))
}

/// `Path(value).is_absolute()`: on Windows a path also needs a drive or a server.
fn is_absolute(path: &str, platform: Platform) -> bool {
    if platform.is_windows() { is_windows_absolute(&windows_path_text(path)) } else { path.starts_with('/') }
}

/// `os.path.expanduser(path)`: `~` is the home folder, and `~name` the one of another user.
fn expand_user(path: &str, platform: Platform, home_of: impl Fn(&str) -> Option<String>) -> String {
    let Some(rest) = path.strip_prefix('~') else { return path.into() };
    let is_separator = |char: char| char == '/' || platform.is_windows() && char == '\\';
    let (name, rest) = rest.split_at(rest.find(is_separator).unwrap_or(rest.len()));
    let Some(home) = home_of(name) else { return path.into() };
    if platform.is_windows() {
        return home + rest;
    }
    let expanded = format!("{}{rest}", home.trim_end_matches('/'));
    if expanded.is_empty() { "/".into() } else { expanded }
}

/// The home folder of the user with this name, or of this user for an empty name.
#[cfg(not(windows))]
pub fn user_home(name: &str) -> Option<String> {
    use asb_core::platform::{home_dir, home_of_user};

    let home = if name.is_empty() { home_dir().ok()? } else { home_of_user(name).ok()?.to_string_lossy().into_owned() };
    Some(home)
}

/// Windows has no user list here: Python takes the folder next to the own home folder when that one has the name of this user.
#[cfg(windows)]
pub fn user_home(name: &str) -> Option<String> {
    let home = asb_core::platform::home_dir().ok()?;
    let user = std::env::var("USERNAME").ok();
    if name.is_empty() || user.as_deref() == Some(name) {
        return Some(home);
    }
    let folder = std::path::Path::new(&home);
    let is_own = folder.file_name()?.to_str() == user.as_deref();
    is_own.then(|| folder.with_file_name(name).to_string_lossy().into_owned())
}

/// The revision of the profile list for `If-Match`: 64 characters 0-9a-f.
pub fn source_revision(value: &Value) -> Option<&str> {
    let is_revision =
        |text: &&str| text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    value.as_str().filter(is_revision)
}

/// The values of a profile that the dialog can edit. The profile changed outside the dialog when they differ.
pub fn source_edit_values(source: &Row) -> [Value; 11] {
    let defaults = [
        ("id", json!("")),
        ("provider", json!("codex")),
        ("label", json!("")),
        ("dataDir", json!("")),
        ("launcher", json!("")),
        ("projectsDir", json!("")),
        ("enabled", json!(true)),
        ("color", json!(SOURCE_COLOR_PRESETS[0].1)),
        ("showMarker", json!(true)),
        ("builtin", json!(false)),
        ("remoteClaude", json!("auto")),
    ];
    defaults.map(|(key, default)| source.get(key).cloned().unwrap_or(default))
}
