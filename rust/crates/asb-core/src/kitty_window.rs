//! The title of one kitty OS window, for the `asb-raise` event (port of `src/kitty-window.mjs`). kitty 0.41 `ls` gives each OS window
//! its `wm_name` and an active tab whose active window has the title that Mutter shows (window title changes call
//! `sync_os_window_title`). On 0.41 `wm_name` is only the startup name (`--name` or the class, "kitty"), so the active window title
//! comes first.

use std::time::Duration;

use serde_json::Value;

use crate::js;
use crate::process::{RunError, RunOptions, run_command};

pub const MAX_TITLE: usize = 512;

/// The windows of a tab: `tab.windows || []`. `None` for a value that is no list, where the baseline throws.
fn windows(tab: &Value) -> Option<&[Value]> {
    match tab.get("windows") {
        Some(Value::Array(windows)) => Some(windows),
        Some(value) if js::truthy(value) => None,
        _ if tab.is_null() => None,
        _ => Some(&[]),
    }
}

/// `list.find((item) => item.is_active === true) || list[0]`. The outer `None` is a `null` item before the active one, where the baseline throws.
fn active_or_first(list: &[Value]) -> Option<Option<&Value>> {
    for item in list {
        if item.is_null() {
            return None;
        }
        if item.get("is_active") == Some(&Value::Bool(true)) {
            return Some(Some(item));
        }
    }
    Some(list.first())
}

/// The parsed `kitty @ ls` reply and the window id that got the focus: the one OS window that holds it gives its title.
/// The title is the active window's; the active tab title and the OS `wm_name` are the fallbacks (0.41 `wm_name` is the startup name).
/// A reply that makes the baseline throw gives `None`, which is the result of its one caller.
pub fn kitty_window_title(os_windows: &Value, window_id: &str) -> Option<String> {
    for os_window in os_windows.as_array()? {
        let tabs = os_window.get("tabs").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let mut holds_window = false;
        for tab in tabs {
            for window in windows(tab)? {
                if window.is_null() {
                    return None;
                }
                // `String(undefined)`
                let id = window.get("id").map_or(Ok("undefined".into()), js::try_string_of);
                holds_window = id.ok()? == window_id;
                if holds_window {
                    break;
                }
            }
            if holds_window {
                break;
            }
        }
        if !holds_window {
            continue;
        }
        let tab = active_or_first(tabs)??;
        let active = active_or_first(windows(tab)?)?;
        return [active.and_then(|window| window.get("title")), tab.get("title"), os_window.get("wm_name")]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|title| (1..=MAX_TITLE).contains(&js::utf16_len(title)))
            .map(str::to_owned);
    }
    None
}

/// Runs `kitty` with a limit of 3 s and 1 MiB of output, and gives its stdout.
pub fn default_kitty(args: &[&str]) -> Result<String, RunError> {
    default_kitty_with(args, 1024 * 1024)
}

pub fn default_kitty_with(args: &[&str], max_buffer: usize) -> Result<String, RunError> {
    let options = RunOptions { timeout: Some(Duration::from_secs(3)), max_buffer, ..RunOptions::default() };
    run_command("kitty", args, &options).map(|output| output.stdout)
}

/// The title of the OS window that holds the focused window id; `None` on any error, so the event carries the PID only.
/// `exec` is `default_kitty` outside tests.
pub fn read_kitty_window_title<E>(
    listen_on: &str,
    window_id: &str,
    exec: impl FnOnce(&[&str]) -> Result<String, E>,
) -> Option<String> {
    let text = exec(&["@", "--to", listen_on, "ls"]).ok()?;
    kitty_window_title(&js::parse(&text).ok()?, window_id)
}
