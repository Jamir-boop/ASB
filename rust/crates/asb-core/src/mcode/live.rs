//! The live mcode processes, and the files that the ASB mcode hook and the Bridge write for a session (`src/mcode-live.mjs`).

use std::collections::HashSet;
use std::io;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::agy::records::{AgyRecord, read_records_of};
use crate::focus::{MAX_LISTEN_ON, ProcessIdentity, is_digits, is_kitty_listen_on, windows_ancestor};
use crate::js;
use crate::path;
use crate::platform::{Env, Platform, env_text};
use crate::platform_paths::{expand_home, records_dir};
use crate::process::{RunError, Runner, powershell};
use crate::references::is_uuid;
use crate::safe_file::read_record;

/// The `status` values of a session in the mcode store after its turn ended.
pub const MCODE_ENDED: [&str; 4] = ["idle", "error", "aborted", "interrupted"];
const MCODE_LEVELS: usize = 10;

/// `mvs_` and 32 lowercase hex digits.
pub fn is_mcode_session_id(id: &str) -> bool {
    id.strip_prefix("mvs_")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
}

/// The Bridge, the peer registry, and the relay take only UUIDs: an mcode receiver registers under UUID v5 of `mcode:<mvs_...>`, in the
/// namespace of the OpenCode receivers; the prefix keeps the two apart.
pub fn mcode_bridge_id(session_id: &str) -> String {
    const NAMESPACE: [u8; 16] = 0xa5b8_c9d0_1e2f_4a3b_8c7d_9e0f_1a2b_3c4d_u128.to_be_bytes();
    let digest = Sha1::new().chain_update(NAMESPACE).chain_update(format!("mcode:{session_id}")).finalize();
    let mut bytes: Vec<u8> = digest[..16].to_vec();
    bytes[6] = bytes[6] & 0x0f | 0x50;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// mcode strips XDG variables from hook environments, so Linux always uses the default state folder on both sides.
pub fn mcode_records_dir(env: &Env, home: &str, platform: Platform) -> String {
    if platform.is_windows() {
        records_dir("mcode", env, home, platform)
    } else {
        path::join(&[home, ".local", "state", "asb", "mcode"])
    }
}

/// Only a relative folder can fail: see `path::resolve_dir`.
pub fn mcode_data_dir(env: &Env, home: &str) -> io::Result<String> {
    let value = |name| Some(js::trim(env_text(env, name))).filter(|value| !value.is_empty());
    let folder = match value("MINIMAX_DATA_DIR").or_else(|| value("MAVIS_DATA_DIR")) {
        Some(folder) => folder.to_owned(),
        None => {
            let profile = value("MINIMAX_PROFILE").filter(|profile| *profile != "default");
            path::join(&[home, &profile.map_or_else(|| ".minimax".to_owned(), |name| format!(".minimax-{name}"))])
        }
    };
    path::resolve_here(&expand_home(&folder, home))
}

pub fn mcode_store_file(data_dir: &str) -> String {
    path::join(&[data_dir, "v2", "sqlite", "runtime-state.sqlite"])
}

/// A live mcode, and the kitty that it runs in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McodeProcess {
    pub identity: ProcessIdentity,
    pub kitty_window_id: Option<String>,
    pub kitty_pid: Option<String>,
    pub kitty_listen_on: Option<String>,
}

/// The first mcode above `parent_pid`, at most 10 levels up, from its command line. `read` is `focus::read_proc` outside tests. A process that
/// ended or has a private command line gives `None`.
pub fn mcode_process(parent_pid: u32, read: impl Fn(u32, &str) -> io::Result<String>) -> Option<McodeProcess> {
    let field =
        |pid: u32, index: usize| read(pid, "stat").ok()?.rsplit(") ").next()?.split(' ').nth(index).map(str::to_owned);
    let is_mcode = |arg: &str| matches!(path::basename(arg), "mcode" | "minimax-code") || arg.contains(".minimax-code");
    let mut pid = parent_pid;
    for _ in 0..MCODE_LEVELS {
        let parent = js::parse_number(&field(pid, 1)?);
        if parent.fract() != 0.0 || !(2.0..=f64::from(u32::MAX)).contains(&parent) {
            return None;
        }
        pid = parent as u32;
        if !read(pid, "cmdline").ok()?.split('\0').any(is_mcode) {
            continue;
        }
        let start_ticks = field(pid, 19).filter(|ticks| is_digits(ticks, 20))?;
        let environ = read(pid, "environ").ok()?;
        let value = |name: &str, valid: &dyn Fn(&str) -> bool| {
            let values = environ.split('\0').filter_map(|item| item.split_once('=')).filter(|(key, _)| *key == name);
            values.map(|(_, value)| value).rfind(|value| valid(value)).map(str::to_owned)
        };
        let listen_on = |value: &str| js::utf16_len(value) <= MAX_LISTEN_ON && is_kitty_listen_on(value);
        return Some(McodeProcess {
            identity: ProcessIdentity { pid, start_ticks },
            kitty_window_id: value("KITTY_WINDOW_ID", &|value| is_digits(value, 10)),
            kitty_pid: value("KITTY_PID", &|value| is_digits(value, 10)),
            kitty_listen_on: value("KITTY_LISTEN_ON", &listen_on),
        });
    }
    None
}

/// On Windows mcode runs as node.exe with `...\@minimax-ai\code\cli.js` (the npm shim mcode.cmd starts it). The hook runs as
/// mcode node.exe -> cmd.exe -> node.exe (asb), and the Bridge as mcode node.exe -> bun.exe: the first such node.exe from `pid` up.
pub fn mcode_windows_process(pid: u32, run: Runner) -> Option<ProcessIdentity> {
    const TEST: &str = r"$x.Name -ieq 'node.exe' -and $x.CommandLine -match '[\\/]@minimax-ai[\\/]code[\\/]'";
    windows_ancestor(pid, TEST, 5, run)
}

/// The session IDs after `--session` in the command lines of the mcode node.exe processes: one CIM scan. Only the IDs leave PowerShell.
pub fn mcode_windows_sessions(run: Runner) -> Result<HashSet<String>, RunError> {
    let script = r#"Get-CimInstance Win32_Process -Filter "Name='node.exe'" -ErrorAction Stop | ForEach-Object {
  if ($_.CommandLine -match '[\\/]@minimax-ai[\\/]code[\\/]' -and $_.CommandLine -match '\s--session\s+["'']?(mvs_[0-9a-fA-F]{32})(?![0-9a-zA-Z_])') { $Matches[1] }
}"#;
    let answer = powershell(script, run)?;
    let answer = answer.replace("\r\n", "\n").to_lowercase();
    let ids = answer.split('\n').map(str::to_owned);
    Ok(ids.filter(|id| is_mcode_session_id(id)).collect())
}

/// `asb-mcode-` and 8 lowercase hex digits: the Windows Terminal window of a session that ASB opened.
pub fn is_mcode_wt_window(value: &str) -> bool {
    static WINDOW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^asb-mcode-[0-9a-f]{8}$").expect("a constant pattern"));
    WINDOW.is_match(value)
}

/// The GUID of a Windows Terminal tab.
pub fn is_mcode_wt_session(value: &str) -> bool {
    is_uuid(value)
}

pub fn mcode_wt_file(dir: &str, id: &str) -> String {
    path::join(&[dir, &format!("{id}.wt.json")])
}

/// The hook saves the time of the last `ask_user` call of a session here (`{ askAtMs }`), before it sends the question. The TUI `ask_user` ends
/// the turn, so the Stop record replaces the time of the record itself. A separate file keeps the record keys that older Bridges accept.
pub fn mcode_ask_file(dir: &str, id: &str) -> String {
    path::join(&[dir, &format!("{id}.ask.json")])
}

/// The time of the last `ask_user` call.
pub fn read_mcode_ask_at_ms(dir: &str, id: &str, platform: Platform) -> Option<f64> {
    if !is_mcode_session_id(id) || dir.is_empty() {
        return None;
    }
    let at_ms = read_record(mcode_ask_file(dir, id), platform)?.get("askAtMs")?.as_f64()?;
    (at_ms.fract() == 0.0 && at_ms > 0.0 && at_ms <= 9_007_199_254_740_991.0).then_some(at_ms)
}

/// What the mcode Bridge (an MCP child of mcode, which gets the full environment) saves next to the hook record: the window name of a session
/// that ASB opened, and the tab GUID. The hook environment has neither.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McodeWt {
    pub window: Option<String>,
    pub session: Option<String>,
}

/// The `.wt.json` file of a session: it must name the same mcode process as `identity`.
pub fn read_mcode_wt(dir: &str, id: &str, identity: &ProcessIdentity, platform: Platform) -> Option<McodeWt> {
    if !is_mcode_session_id(id) || identity.pid == 0 {
        return None;
    }
    let value = read_record(mcode_wt_file(dir, id), platform)?;
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    if value.get("agyPid")?.as_f64() != Some(f64::from(identity.pid))
        || text("agyStartTicks") != Some(&identity.start_ticks)
    {
        return None;
    }
    let window = text("wtWindow").filter(|window| is_mcode_wt_window(window)).map(str::to_owned);
    let session = text("wtSession").filter(|session| is_mcode_wt_session(session)).map(str::to_owned);
    (window.is_some() || session.is_some()).then_some(McodeWt { window, session })
}

pub fn read_mcode_records(records_dir: &str, home: &str) -> Vec<AgyRecord> {
    read_records_of(records_dir, home, is_mcode_session_id)
}
