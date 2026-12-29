//! Finds the kitty window that already runs an OpenCode TUI for one session: by the session argument, or by the folder and the window title
//! (`src/opencode-kitty.mjs`). ASB reads only KITTY_WINDOW_ID and KITTY_LISTEN_ON from the environment of an OpenCode process, and keeps
//! nothing.
//!
//! `proc_dir` is `/proc`, and `exec` is `default_kitty` outside tests.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};

use serde_json::Value;

use crate::focus::{
    KittyFocus, KittyRecord, KittyTarget, focus_kitty_target, kitty_ancestor, kitty_focus_target, proc_info,
};
use crate::folder::read_dir_sorted;
use crate::js::{self, Units};
use crate::path;
use crate::thread::Field;

const MAX_CANDIDATES: usize = 64;
const MAX_ENVIRON: u64 = 256 * 1024;

/// The TUI title of a session title, as OpenCode sets it. The cut can split an emoji: such a title is equal to no window title that kitty writes,
/// because kitty decodes the bytes of a title. The baseline finds it equal to a title with the same half emoji as an escape in the reply, and the
/// port, which reads that escape as U+FFFD, does not (D-36).
pub fn open_code_window_title(title: &str) -> Units {
    if js::utf16_len(title) > 40 {
        Units::from(title).slice(0, Some(37)).between("OC | ", "…")
    } else {
        Units::from(title).between("OC | ", "")
    }
}

/// A live OpenCode TUI in a kitty window that takes remote control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCodeWindow {
    pub pid: u32,
    pub args: Vec<String>,
    pub target: KittyTarget,
    /// The kitty process goes into the `asb-raise` event.
    pub kitty_pid: u32,
}

/// A live OpenCode TUI in kitty that names no session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownTui {
    pub pid: u32,
    pub cwd: String,
    /// The title of its kitty window; empty when kitty gives none.
    pub title: String,
}

/// The sessions that the live OpenCode TUIs show now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalSessions {
    /// The ID of each session that a TUI has as its argument.
    pub ids: HashSet<String>,
    pub shown: Vec<ShownTui>,
}

/// `^ses_[A-Za-z0-9]{1,64}$`
fn is_session_id(id: &str) -> bool {
    id.strip_prefix("ses_")
        .is_some_and(|id| (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// The values of `KITTY_WINDOW_ID` and `KITTY_LISTEN_ON`; empty for a missing one.
fn kitty_env(pid: u32, proc_dir: &str) -> io::Result<(String, String)> {
    let mut bytes = Vec::new();
    File::open(path::join(&[proc_dir, &pid.to_string(), "environ"]))?.take(MAX_ENVIRON).read_to_end(&mut bytes)?;
    let value = |name: &[u8]| -> String {
        let found = bytes.split(|byte| *byte == 0).find_map(|entry| entry.strip_prefix(name));
        // Latin-1, not UTF-8.
        found.unwrap_or_default().iter().copied().map(char::from).collect()
    };
    Ok((value(b"KITTY_WINDOW_ID="), value(b"KITTY_LISTEN_ON=")))
}

/// The value of each `--session <id>`, `-s <id>`, `--session=<id>`, and `-s=<id>`.
fn session_arguments(args: &[String]) -> impl Iterator<Item = &str> {
    args.iter().enumerate().skip(1).filter_map(|(index, arg)| match arg.as_str() {
        "--session" | "-s" => args.get(index + 1).map(String::as_str),
        arg => arg.strip_prefix("--session=").or_else(|| arg.strip_prefix("-s=")),
    })
}

struct Candidate {
    pid: u32,
    args: Vec<String>,
    target: Option<(KittyTarget, u32)>,
}

fn kitty_target(pid: u32, proc_dir: &str) -> Option<(KittyTarget, u32)> {
    let (window_id, listen_on) = kitty_env(pid, proc_dir).ok()?;
    let kitty_pid = kitty_ancestor(pid, proc_dir)?;
    let record = KittyRecord { pid, window_id: &window_id, kitty_pid: &kitty_pid.to_string(), listen_on: &listen_on };
    Some((kitty_focus_target(&record, proc_dir)?, kitty_pid))
}

/// A live `opencode` process of this user that is not `serve`, with its kitty target when it has one.
fn candidate(name: &str, proc_dir: &str) -> Option<Candidate> {
    let pid = name.parse().ok().filter(|_| name.bytes().all(|byte| byte.is_ascii_digit()))?;
    if proc_info(pid, proc_dir)?.comm != "opencode" {
        return None;
    }
    let command_line = fs::read(path::join(&[proc_dir, name, "cmdline"])).ok()?;
    let args: Vec<String> =
        String::from_utf8_lossy(&command_line).split('\0').filter(|arg| !arg.is_empty()).map(str::to_owned).collect();
    if args.get(1).is_some_and(|arg| arg == "serve") {
        return None;
    }
    Some(Candidate { pid, args, target: kitty_target(pid, proc_dir) })
}

fn open_code_candidates(proc_dir: &str) -> Vec<Candidate> {
    let names = read_dir_sorted(proc_dir).unwrap_or_default();
    names.iter().filter_map(|name| candidate(name, proc_dir)).take(MAX_CANDIDATES).collect()
}

/// The title of each window in a `kitty @ ls` reply, by the window ID: OS windows, then their tabs, then the windows. `None` for a reply of
/// another form.
///
/// The baseline has another match for some replies that kitty does not write, for example `tabs` that is no list, or two windows with one ID (D-36).
fn window_titles(reply: &str) -> Option<HashMap<String, String>> {
    /// `value[key] || []`
    fn items<'a>(value: &'a Value, key: &str) -> Option<&'a [Value]> {
        match value.get(key) {
            Some(Value::Array(items)) => Some(items),
            Some(value) if js::truthy(value) => None,
            _ if value.is_null() => None,
            _ => Some(&[]),
        }
    }
    let reply = js::parse(reply).ok()?;
    let mut titles = HashMap::new();
    for os_window in reply.as_array()? {
        for tab in items(os_window, "tabs")? {
            for window in items(tab, "windows")? {
                if window.is_null() {
                    return None;
                }
                let Some(id) = window.get("id") else { continue };
                let title = window.get("title").and_then(Value::as_str).unwrap_or_default();
                titles.insert(js::string_of(id).into_owned(), title.to_owned());
            }
        }
    }
    Some(titles)
}

fn working_folder(pid: u32, proc_dir: &str) -> Option<String> {
    let folder = fs::read_link(path::join(&[proc_dir, &pid.to_string(), "cwd"])).ok()?;
    Some(folder.to_string_lossy().into_owned())
}

/// The ID of each session that a live OpenCode TUI shows now, and the folder and kitty window title of each other TUI in kitty.
pub fn open_code_terminal_sessions<E>(proc_dir: &str, exec: impl Fn(&[&str]) -> Result<String, E>) -> TerminalSessions {
    let mut sessions = TerminalSessions::default();
    // One call for each socket, also when it fails.
    let mut titles_by_socket = HashMap::new();
    for Candidate { pid, args, target } in open_code_candidates(proc_dir) {
        if let Some(id) = session_arguments(&args).find(|value| is_session_id(value)) {
            sessions.ids.insert(id.to_owned());
            continue;
        }
        let Some((KittyTarget { listen_on, window_id }, _)) = target else { continue };
        let titles = titles_by_socket.entry(listen_on).or_insert_with_key(|listen_on| {
            exec(&["@", "--to", listen_on, "ls"]).ok().and_then(|reply| window_titles(&reply)).unwrap_or_default()
        });
        let Some(title) = titles.get(&window_id) else { continue };
        let Some(cwd) = working_folder(pid, proc_dir) else { continue };
        sessions.shown.push(ShownTui { pid, cwd, title: title.clone() });
    }
    sessions
}

/// The session of an open, as its row has it.
#[derive(Clone, Copy, Debug, Default)]
pub struct WantedSession<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub cwd: &'a str,
    /// `terminalPid` of the last scan: with a scan, only the TUI that it matched counts, and the folder does not.
    pub matched_pid: Field<u32>,
}

/// The TUI with the session argument, else the title of the TUI matched by the scan is checked again.
pub fn find_open_code_kitty_window<E>(
    session: &WantedSession,
    proc_dir: &str,
    exec: impl Fn(&[&str]) -> Result<String, E>,
) -> Option<OpenCodeWindow> {
    let mut windows: Vec<OpenCodeWindow> = open_code_candidates(proc_dir)
        .into_iter()
        .filter_map(|Candidate { pid, args, target }| {
            target.map(|(target, kitty_pid)| OpenCodeWindow { pid, args, target, kitty_pid })
        })
        .collect();
    let by_session = windows.iter().position(|window| session_arguments(&window.args).any(|id| id == session.id));
    if let Some(index) = by_session {
        return Some(windows.swap_remove(index));
    }
    if session.title.is_empty() || session.cwd.is_empty() {
        return None;
    }
    let expected = open_code_window_title(session.title);
    windows.into_iter().find(|OpenCodeWindow { pid, args, target, .. }| {
        let is_wanted = match session.matched_pid {
            Field::Absent => working_folder(*pid, proc_dir).is_some_and(|cwd| cwd == session.cwd),
            Field::Null => false,
            Field::Value(matched) => *pid == matched,
        };
        if session_arguments(args).next().is_some() || !is_wanted {
            return false;
        }
        let window = format!("id:{}", target.window_id);
        let reply = exec(&["@", "--to", &target.listen_on, "ls", "--match", &window]).ok();
        let titles = reply.and_then(|reply| window_titles(&reply)).unwrap_or_default();
        titles.get(&target.window_id).is_some_and(|title| Units::from(title.as_str()) == expected)
    })
}

/// Focuses the found window. `None` on any error, so the caller can start a new one.
pub fn focus_open_code_kitty_window<E>(
    window: &OpenCodeWindow,
    exec: impl Fn(&[&str]) -> Result<String, E>,
) -> Option<KittyFocus> {
    let title = focus_kitty_target(&window.target, exec).ok()?;
    Some(KittyFocus { kitty_pid: Some(window.kitty_pid), title })
}
