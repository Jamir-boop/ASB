//! The kitty window of a session: which process runs in it, and its focus. agy, Pi, mcode, and OpenCode use the same rules
//! (`src/antigravity-data.mjs`).

use std::fs;
use std::io;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::js;
use crate::kitty_window::read_kitty_window_title;
use crate::opener::OpenError;
use crate::path;
use crate::platform::Platform;
use crate::process::{Runner, powershell};
use crate::references::is_uuid;
use crate::runtime_text::uninterrupted;
use crate::safe_file::{owned, read_record};

pub const AGY_FOCUS_ERROR: &str = "ASB could not focus this agy session in kitty.";
/// How many parents of a process can be between it and its kitty.
const KITTY_LEVELS: usize = 8;
const AGY_LEVELS: usize = 8;
/// The largest `KITTY_LISTEN_ON`, in characters.
pub const MAX_LISTEN_ON: usize = 300;

/// `AGY_LISTEN_ON`: a socket path or an abstract socket name of kitty, `^unix:(?:/|@)[^\x00-\x1f\x7f]+$`. A record also has the limit
/// `MAX_LISTEN_ON`.
pub fn is_kitty_listen_on(value: &str) -> bool {
    value.strip_prefix("unix:").is_some_and(|name| {
        name.len() > 1 && name.starts_with(['/', '@']) && !name.chars().any(|char| char.is_ascii_control())
    })
}

/// 1 to `max` ASCII digits.
pub fn is_digits(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// A process with its start time, so that a used PID of another process does not match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_ticks: String,
}

/// `/proc/<pid>/<name>`
pub fn read_proc(pid: u32, name: &str) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(format!("/proc/{pid}/{name}"))?).into_owned())
}

/// The first agy above `parent_pid`, at most 8 levels up. The installed line runs the client as agy -> sh -> sh -> timeout -> sh
/// (scripts/asb) -> node (shorter under bash). `read` is `read_proc` outside tests.
pub fn agy_process(parent_pid: u32, read: impl Fn(u32, &str) -> io::Result<String>) -> Option<ProcessIdentity> {
    // The fields after the command name: [0] is field 3 (state), [1] field 4 (parent PID), [19] field 22 (start ticks).
    let field =
        |pid: u32, index: usize| read(pid, "stat").ok()?.rsplit(") ").next()?.split(' ').nth(index).map(str::to_owned);
    let mut pid = parent_pid;
    for _ in 0..AGY_LEVELS {
        let parent = js::parse_number(&field(pid, 1)?);
        if parent.fract() != 0.0 || !(2.0..=f64::from(u32::MAX)).contains(&parent) {
            return None;
        }
        pid = parent as u32;
        if js::trim(&read(pid, "comm").ok()?) == "agy" {
            let start_ticks = field(pid, 19).filter(|ticks| is_digits(ticks, 20))?;
            return Some(ProcessIdentity { pid, start_ticks });
        }
    }
    None
}

/// The first process from `parent_pid` up, at most `levels` levels, whose Win32_Process `$x` passes `test` (a fixed PowerShell condition,
/// never caller text).
pub fn windows_ancestor(parent_pid: u32, test: &'static str, levels: u32, run: Runner) -> Option<ProcessIdentity> {
    static ANSWER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]{1,10}) ([0-9]{1,20})[\s\u{feff}--\u{85}]*$").expect("a constant pattern")
    });
    if parent_pid <= 1 {
        return None;
    }
    let script = format!(
        r#"$p = {parent_pid}
for ($i = 0; $i -lt {levels} -and $p -gt 1; $i++) {{
  $x = Get-CimInstance Win32_Process -Filter "ProcessId=$p" -ErrorAction Stop
  if (-not $x) {{ break }}
  if ({test}) {{ "$($x.ProcessId) $($x.CreationDate.ToFileTimeUtc())"; break }}
  $p = $x.ParentProcessId
}}"#
    );
    let answer = powershell(&script, run).ok()?;
    let parts = ANSWER.captures(&answer)?;
    let pid = parts[1].parse().ok().filter(|pid| *pid > 1)?;
    Some(ProcessIdentity { pid, start_ticks: parts[2].to_owned() })
}

/// The Windows hook client is agy.exe -> cmd.exe -> node.exe. Finds the first agy.exe, at most 4 levels from the parent.
pub fn agy_windows_process(parent_pid: u32, run: Runner) -> Option<ProcessIdentity> {
    windows_ancestor(parent_pid, "$x.Name -ieq 'agy.exe'", 4, run)
}

/// The command name and the parent of a process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcInfo {
    pub comm: String,
    /// 0 when it is not known.
    pub parent_pid: u32,
}

/// A process of this user that is not a zombie, from `<proc_dir>/<pid>/stat`. `proc_dir` is `/proc` outside tests.
pub fn proc_info(pid: u32, proc_dir: &str) -> Option<ProcInfo> {
    let folder = path::join(&[proc_dir, &pid.to_string()]);
    if !owned(&uninterrupted(|| fs::metadata(&folder)).ok()?, Platform::CURRENT) {
        return None;
    }
    let text = fs::read(path::join(&[&folder, "stat"])).ok()?;
    let text = String::from_utf8_lossy(&text);
    let (start, rest) = text.rsplit_once(')')?;
    let (_, comm) = start.split_once('(')?;
    let mut fields = rest.get(1..)?.split(' ');
    if fields.next() == Some("Z") {
        return None;
    }
    let parent_pid = fields.next().and_then(|pid| pid.trim_end().parse().ok()).unwrap_or(0);
    Some(ProcInfo { comm: comm.to_owned(), parent_pid })
}

/// The kitty of a live session as its record names it. A missing member is an empty text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KittyRecord<'a> {
    /// The process of the session.
    pub pid: u32,
    pub window_id: &'a str,
    pub kitty_pid: &'a str,
    pub listen_on: &'a str,
}

/// A kitty window that takes remote control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KittyTarget {
    pub listen_on: String,
    pub window_id: String,
}

/// The window of a live record (`agyFocusTarget`): a kitty window ID, a live kitty of this user that is an ancestor of the PID of the
/// session (the record has no kitty start ticks, so the ancestry is the reused-PID check), and a listen-on socket that this user owns or an
/// abstract name with the kitty PID.
pub fn kitty_focus_target(record: &KittyRecord, proc_dir: &str) -> Option<KittyTarget> {
    let KittyRecord { pid, window_id, kitty_pid, listen_on } = *record;
    if !is_digits(window_id, 10)
        || !is_digits(kitty_pid, 10)
        || js::utf16_len(listen_on) > MAX_LISTEN_ON
        || !is_kitty_listen_on(listen_on)
    {
        return None;
    }
    let kitty: u32 = kitty_pid.parse().ok()?;
    if proc_info(kitty, proc_dir)?.comm != "kitty" {
        return None;
    }
    let mut ancestor = pid;
    for _ in 0..KITTY_LEVELS {
        if ancestor == kitty {
            break;
        }
        ancestor = proc_info(ancestor, proc_dir).map_or(0, |info| info.parent_pid);
    }
    let name = listen_on.strip_prefix("unix:")?;
    let own_socket = if name.starts_with('@') {
        let own = format!("kitty-{kitty}");
        name.match_indices(&own)
            .any(|(index, _)| !name[index + own.len()..].starts_with(|char: char| char.is_ascii_digit()))
    } else {
        is_own_socket(name)
    };
    (ancestor == kitty && own_socket)
        .then(|| KittyTarget { listen_on: listen_on.to_owned(), window_id: window_id.to_owned() })
}

#[cfg(unix)]
fn is_own_socket(file: &str) -> bool {
    use std::os::unix::fs::FileTypeExt;
    uninterrupted(|| fs::symlink_metadata(file))
        .is_ok_and(|info| info.file_type().is_socket() && owned(&info, Platform::CURRENT))
}

#[cfg(not(unix))]
fn is_own_socket(_file: &str) -> bool {
    false
}

/// The kitty ancestor of a process of this user, at most eight levels up.
pub fn kitty_ancestor(pid: u32, proc_dir: &str) -> Option<u32> {
    let mut info = proc_info(pid, proc_dir)?;
    for _ in 0..KITTY_LEVELS {
        let parent = info.parent_pid;
        if parent == 0 {
            return None;
        }
        info = proc_info(parent, proc_dir)?;
        if info.comm == "kitty" {
            return Some(parent);
        }
    }
    None
}

/// Focuses a kitty window, and gives the title of its OS window when kitty tells it. `exec` runs `kitty` with these arguments and gives
/// its stdout; an error is an error of the focus itself.
pub fn focus_kitty_target<E>(
    target: &KittyTarget,
    exec: impl Fn(&[&str]) -> Result<String, E>,
) -> Result<Option<String>, E> {
    let window = format!("id:{}", target.window_id);
    exec(&["@", "--to", &target.listen_on, "focus-window", "--match", &window])?;
    Ok(read_kitty_window_title(&target.listen_on, &target.window_id, exec))
}

/// The result of a focus, for the `asb-raise` event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KittyFocus {
    pub kitty_pid: Option<u32>,
    pub title: Option<String>,
}

/// The open of a focusable agy row: the record `<data_dir>/<id>.json` is read and checked again now; any failure is the one open error.
/// `valid_record` is `validAgyRecord` of the agy reader, `start_of` is `process_start`, and `exec` is `kitty` outside tests.
pub fn focus_agy_in_kitty<E>(
    data_dir: &str,
    id: &str,
    proc_dir: &str,
    valid_record: impl Fn(&Value, &str) -> bool,
    start_of: impl Fn(u32) -> Option<String>,
    exec: impl Fn(&[&str]) -> Result<String, E>,
) -> Result<KittyFocus, OpenError> {
    let focus = || {
        if !is_uuid(id) || data_dir.is_empty() {
            return None;
        }
        let record = read_record(path::join(&[data_dir, &format!("{id}.json")]), Platform::CURRENT)?;
        let text = |key: &str| record.get(key).and_then(Value::as_str).unwrap_or_default();
        let pid = u32::try_from(record.get("agyPid")?.as_u64()?).ok()?;
        if !valid_record(&record, id) || start_of(pid)? != text("agyStartTicks") {
            return None;
        }
        let kitty_pid = text("kittyPid");
        let record = KittyRecord { pid, window_id: text("kittyWindowId"), kitty_pid, listen_on: text("kittyListenOn") };
        let target = kitty_focus_target(&record, proc_dir)?;
        let title = focus_kitty_target(&target, exec).ok()?;
        Some(KittyFocus { kitty_pid: kitty_pid.parse().ok().filter(|pid| *pid != 0), title })
    };
    focus().ok_or_else(|| OpenError(AGY_FOCUS_ERROR.to_owned()))
}
