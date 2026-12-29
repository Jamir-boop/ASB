//! The desktop app of an open (`src/app-raise.mjs`): the GNOME Shell extension gets one `asb-raise` event per successful open, and an app
//! launch names the `.desktop` file that the event raises. Reads desktop files only.

use indexmap::IndexSet;

use crate::js;
use crate::opencode_app::{application_folders, desktop_files, xdg_folders};
use crate::path;
use crate::platform::{Env, Platform, env_text};
use crate::runtime_text::read_text;

/// `^[A-Za-z0-9._-]{1,128}\.desktop$`
pub fn is_app_id(id: &str) -> bool {
    id.strip_suffix(".desktop").is_some_and(|name| {
        (1..=128).contains(&name.len())
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    })
}

/// The link type of each builtin source.
fn link_mime(provider: &str) -> &'static str {
    match provider {
        "claude-desktop-code" => "x-scheme-handler/claude",
        "codex" => "x-scheme-handler/codex",
        _ => "",
    }
}

/// The Exec first word per the desktop entry spec: a quoted first word gives its text, with an escaped quote or backslash as one
/// character; else the text up to the first blank.
pub fn exec_program(exec: &str) -> String {
    let value = exec.trim_start_matches(js::is_white_space);
    let Some(quoted) = value.strip_prefix('"') else {
        return value.split(js::is_white_space).next().unwrap_or_default().to_owned();
    };
    let mut text = String::new();
    let mut chars = quoted.chars();
    while let Some(char) = chars.next() {
        match char {
            '"' => return text,
            '\\' => text.push(chars.next().unwrap_or('\\')),
            _ => text.push(char),
        }
    }
    String::new()
}

/// The folders of the XDG MIME Applications spec order: the config folders, then the application folders. A relative path is ignored.
pub fn mime_apps_folders(env: &Env, home: &str) -> Vec<String> {
    xdg_folders(env, "XDG_CONFIG_HOME", &path::join(&[home, ".config"]), "XDG_CONFIG_DIRS", "/etc/xdg")
        .chain(application_folders(env, home))
        .collect()
}

/// The `[Default Applications]` value of a mimeapps.list text for the type, or `None` when the file has no key for it. A key of another
/// section (for example `[Added Associations]`) does not count.
pub fn default_application<'a>(text: &'a str, mime: &str) -> Option<&'a str> {
    let mut section = false;
    for line in text.split('\n').map(js::trim) {
        if line.starts_with('[') {
            section = line == "[Default Applications]";
        } else if let Some((name, value)) = line.split_once('=').filter(|_| section)
            && !name.is_empty()
            && js::trim(name) == mime
        {
            return Some(value);
        }
    }
    None
}

/// The first id of the user's default handler for the type that is one of the matched files, or `None`. The first file that has a key for
/// the type decides, in the spec order: each `<desktop>-mimeapps.list` of `$XDG_CURRENT_DESKTOP` (split on `:`, lower case), then
/// `mimeapps.list`, in each folder. Reads the few small files on each two-match lookup, with no process and no cache.
fn default_handler(ids: &IndexSet<String>, mime: &str, env: &Env, home: &str) -> Option<String> {
    let desktops = env_text(env, "XDG_CURRENT_DESKTOP").to_lowercase();
    let mut names: Vec<String> =
        desktops.split(':').filter(|name| !name.is_empty()).map(|name| format!("{name}-mimeapps.list")).collect();
    names.push("mimeapps.list".to_owned());
    for folder in mime_apps_folders(env, home) {
        for name in &names {
            let Ok(text) = read_text(path::join(&[&folder, name])) else { continue };
            let Some(value) = default_application(&text, mime) else { continue };
            // An id that is not one of the matched files is skipped; with none left, the next file decides (the spec's installed rule).
            if let Some(id) = value.split(';').map(js::trim).find(|id| ids.contains(*id)) {
                return Some(id.to_owned());
            }
        }
    }
    None
}

/// The app of an open. An empty text is no value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AppQuery<'a> {
    /// The launcher of an added source.
    pub launcher: &'a str,
    /// The provider of a builtin source.
    pub provider: &'a str,
    /// A link type that comes before the one of the provider, for example `x-scheme-handler/opencode`.
    pub link_type: &'a str,
}

/// The one `.desktop` id of an app open, or `None`. A source with a launcher names the file whose Exec first word is the launcher; a builtin
/// source, or a given link type (an OpenCode app scheme), names the file that registers that link type. Two or more files that claim the
/// link type use the user's default handler from the mimeapps.list files; with no default, or a default that is not one of them, `None`: the
/// wrong app is worse than none.
pub fn find_desktop_app_id(query: &AppQuery, env: &Env, home: &str, platform: Platform) -> Option<String> {
    let AppQuery { launcher, provider, link_type } = *query;
    let mime = if link_type.is_empty() { link_mime(provider) } else { link_type };
    if platform != Platform::Linux || (launcher.is_empty() && mime.is_empty()) {
        return None;
    }
    // The baseline has a list for 60 s, but no call uses it: each lookup reads the folders.
    let ids: IndexSet<String> = desktop_files(env, home)
        .into_iter()
        .filter(|file| {
            if launcher.is_empty() {
                file.has_mime(mime)
            } else {
                file.values("Exec").next().is_some_and(|exec| exec_program(exec) == launcher)
            }
        })
        .map(|file| file.name)
        .collect();
    let id = match ids.len() {
        0 => None,
        1 => ids.first().cloned(),
        _ => default_handler(&ids, mime, env, home),
    };
    id.filter(|id| is_app_id(id))
}
