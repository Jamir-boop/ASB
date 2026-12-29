//! The top-bar extension in the settings of GNOME Shell (the panel functions of `scripts/asb-package.mjs`).

use std::time::Duration;

use asb_core::js;
use asb_core::process::{ErrorForm, Input, RunError, RunOptions, Runner};

pub const PANEL_UUID: &str = "asb@jamir-boop.github.io";
const LIST: [&str; 2] = ["org.gnome.shell", "enabled-extensions"];

/// `execFileSync` with `stdio: ['ignore', 'pipe', 'ignore']` and 5 s.
pub(crate) const QUIET: RunOptions = RunOptions {
    env: None,
    cwd: None,
    input: Input::Empty,
    ignore_stderr: true,
    timeout: Some(Duration::from_secs(5)),
    max_buffer: 1024 * 1024,
    windows_hide: false,
    errors: ErrorForm::ExecFileSync,
};

/// `execFile` with 5 s, for `asb features` and `asb setup`: it knows no `stdio`.
pub fn exec_file_options() -> RunOptions<'static> {
    RunOptions { timeout: QUIET.timeout, ..RunOptions::default() }
}

/// The major version of GNOME Shell; 0 when it is not known.
pub fn gnome_shell_major(run: Runner, options: &RunOptions) -> f64 {
    let Ok(output) = run("gnome-shell", &["--version"], options) else { return 0.0 };
    let major = |line: &str| {
        let version = line.strip_prefix("GNOME Shell ")?;
        let end = version.find(|char: char| !char.is_ascii_digit()).filter(|end| *end > 0)?;
        version[end..].starts_with('.').then(|| js::parse_number(&version[..end]))
    };
    output.stdout.split(['\n', '\r', '\u{2028}', '\u{2029}']).find_map(major).unwrap_or(0.0)
}

/// The start of `rest` as a text in quotes, and what follows it.
fn quoted(rest: &str) -> Option<(String, &str)> {
    let quote = rest.chars().next().filter(|char| matches!(char, '\'' | '"'))?;
    let mut value = String::new();
    let mut chars = rest[1..].chars();
    loop {
        match chars.next()? {
            char if char == quote => return Some((value, chars.as_str())),
            '\\' => value.push(chars.next().filter(|char| matches!(char, '\'' | '"' | '\\'))?),
            '\n' | '\r' => return None,
            char => value.push(char),
        }
    }
}

/// A list of texts as `gsettings` prints it. `None` for another text.
pub fn parse_string_list(text: &str) -> Option<Vec<String>> {
    let text = js::trim(text);
    let without_type = text.strip_prefix("@as").filter(|rest| rest.starts_with(js::is_white_space));
    let mut rest = js::trim(js::trim(without_type.unwrap_or(text)).strip_prefix('[')?);
    let mut list = Vec::new();
    if rest == "]" {
        return Some(list);
    }
    loop {
        let (value, after) = quoted(rest)?;
        list.push(value);
        let after = after.trim_start_matches(js::is_white_space);
        if after == "]" {
            return Some(list);
        }
        rest = after.strip_prefix(',')?.trim_start_matches(js::is_white_space);
    }
}

pub fn format_string_list(list: &[String]) -> String {
    let texts = list.iter().map(|value| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")));
    format!("[{}]", texts.collect::<Vec<_>>().join(", "))
}

/// The enabled extensions; `None` for an output that is no list.
pub fn enabled_extensions(run: Runner) -> Result<Option<Vec<String>>, RunError> {
    Ok(parse_string_list(&run("gsettings", &["get", LIST[0], LIST[1]], &exec_file_options())?.stdout))
}

fn set_panel(enabled: bool, run: Runner) -> bool {
    let Ok(Some(mut list)) = enabled_extensions(run) else { return false };
    if list.iter().any(|item| item == PANEL_UUID) == enabled {
        return true;
    }
    if enabled {
        list.push(PANEL_UUID.to_owned());
    } else {
        list.retain(|item| item != PANEL_UUID);
    }
    run("gsettings", &["set", LIST[0], LIST[1], &format_string_list(&list)], &exec_file_options()).is_ok()
}

/// False when the list of GNOME Shell cannot be read or written.
pub fn enable_panel(run: Runner) -> bool {
    set_panel(true, run)
}

/// False when the list of GNOME Shell cannot be read or written.
pub fn disable_panel(run: Runner) -> bool {
    set_panel(false, run)
}
