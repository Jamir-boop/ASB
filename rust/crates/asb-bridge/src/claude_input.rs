//! Native input into Claude Code sessions on Linux.

#[cfg(target_os = "linux")]
use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::agy::mailbox::typed_agy_text;
use asb_core::focus::{is_digits, is_kitty_listen_on};
use asb_core::folder::read_dir_sorted;
use asb_core::js::{self, Lossless, Units};
use asb_core::platform::Platform;
use asb_core::process::random_hex;
use indexmap::IndexMap;
use regex::Regex;
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep};

use crate::host::LocalFuture;
use crate::platform::exec_file;
use crate::terminal_host::kitty;
use crate::zod::pattern;

const EXEC_MAX_BUFFER: usize = 4 * 1024 * 1024;
const INPUT_TIMEOUT: Duration = Duration::from_secs(3);
const INPUT_RETRY_DELAY: Duration = Duration::from_millis(10);
const PTY_CHUNK_BYTES: usize = 1024;

#[cfg(target_os = "linux")]
const DEFAULT_NONBLOCK_FLAG: u64 = libc::O_NONBLOCK as u64;
#[cfg(not(target_os = "linux"))]
const DEFAULT_NONBLOCK_FLAG: u64 = 0o4000;

/// Outcome of attempting native input delivery into a Claude Code session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeNativeOutcome {
    Sent,
    TargetChanged,
    Fallback,
}

/// Parsed pty master info from `/proc/<pid>/fdinfo/<fd>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtyMasterInfo {
    pub index: String,
    pub non_blocking: bool,
}

/// Pair of raw descriptor numbers returned by `pidfd_open` + `pidfd_getfd`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DupFds {
    pub pidfd: i32,
    pub dup_fd: i32,
}

pub type ReadFileFn = Rc<dyn Fn(String) -> LocalFuture<'static, io::Result<String>>>;
pub type ReadlinkFn = Rc<dyn Fn(String) -> LocalFuture<'static, io::Result<String>>>;
pub type ReaddirFn = Rc<dyn Fn(String) -> LocalFuture<'static, io::Result<Vec<String>>>>;
pub type OpenSyncFn = Rc<dyn Fn(&str) -> io::Result<i32>>;
pub type WriteSyncFn = Rc<dyn Fn(i32, &[u8]) -> io::Result<usize>>;
pub type CloseSyncFn = Rc<dyn Fn(i32)>;
pub type ExecFileFn = Rc<dyn Fn(String, Vec<String>) -> LocalFuture<'static, io::Result<String>>>;
pub type ExecKittyFn = Rc<dyn Fn(Vec<String>, Option<String>) -> LocalFuture<'static, io::Result<String>>>;
pub type PidfdGetFdFn = Rc<dyn Fn(u32, u32) -> Option<DupFds>>;

/// Injectable dependencies.
pub struct ClaudeInputDeps {
    pub platform: Platform,
    pub non_block_flag: u64,
    pub read_file: ReadFileFn,
    pub readlink: ReadlinkFn,
    pub readdir: ReaddirFn,
    pub open_sync: OpenSyncFn,
    pub write_sync: WriteSyncFn,
    pub close_sync: CloseSyncFn,
    pub exec_file: ExecFileFn,
    pub exec_kitty: ExecKittyFn,
    pub pidfd_get_fd: PidfdGetFdFn,
}

impl ClaudeInputDeps {
    /// Production dependencies for the current OS (owning all opened descriptors inside a private table).
    pub fn default_system() -> Self {
        #[cfg(target_os = "linux")]
        let table: Rc<RefCell<IndexMap<i32, std::fs::File>>> = Rc::new(RefCell::new(IndexMap::new()));

        #[cfg(target_os = "linux")]
        let open_sync: OpenSyncFn = {
            use std::os::fd::AsRawFd as _;
            use std::os::unix::fs::OpenOptionsExt as _;
            let t = Rc::clone(&table);
            Rc::new(move |path: &str| {
                let file = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(path)?;
                let raw = file.as_raw_fd();
                t.borrow_mut().insert(raw, file);
                Ok(raw)
            })
        };
        #[cfg(not(target_os = "linux"))]
        let open_sync: OpenSyncFn = Rc::new(|_| Err(io::Error::other("unsupported platform")));

        #[cfg(target_os = "linux")]
        let write_sync: WriteSyncFn = {
            use std::io::Write as _;
            let t = Rc::clone(&table);
            Rc::new(move |fd: i32, data: &[u8]| {
                let mut map = t.borrow_mut();
                let file = map.get_mut(&fd).ok_or_else(|| io::Error::other("unknown fd"))?;
                file.write(data)
            })
        };
        #[cfg(not(target_os = "linux"))]
        let write_sync: WriteSyncFn = Rc::new(|_, _| Err(io::Error::other("unsupported platform")));

        #[cfg(target_os = "linux")]
        let close_sync: CloseSyncFn = {
            let t = Rc::clone(&table);
            Rc::new(move |fd: i32| {
                t.borrow_mut().shift_remove(&fd);
            })
        };
        #[cfg(not(target_os = "linux"))]
        let close_sync: CloseSyncFn = Rc::new(|_| {});

        #[cfg(target_os = "linux")]
        let pidfd_fn: PidfdGetFdFn = {
            use std::os::fd::AsRawFd as _;
            let t = Rc::clone(&table);
            Rc::new(move |peer_pid: u32, peer_fd: u32| {
                let (pidfd_file, dup_file) = pidfd_get_fd(peer_pid, peer_fd)?;
                let pidfd = pidfd_file.as_raw_fd();
                let dup_fd = dup_file.as_raw_fd();
                let mut map = t.borrow_mut();
                map.insert(pidfd, pidfd_file);
                map.insert(dup_fd, dup_file);
                Some(DupFds { pidfd, dup_fd })
            })
        };
        #[cfg(not(target_os = "linux"))]
        let pidfd_fn: PidfdGetFdFn = Rc::new(|_, _| None);

        Self {
            platform: Platform::CURRENT,
            non_block_flag: DEFAULT_NONBLOCK_FLAG,
            read_file: Rc::new(|path| {
                Box::pin(async move {
                    let bytes = tokio::fs::read(&path).await?;
                    Ok(String::from_utf8_lossy(&bytes).into_owned())
                })
            }),
            readlink: Rc::new(|path| {
                Box::pin(async move {
                    let target = tokio::fs::read_link(&path).await?;
                    Ok(target.to_string_lossy().into_owned())
                })
            }),
            readdir: Rc::new(|path| {
                Box::pin(async move {
                    // The first holder of a file wins, and the kernel lists processes and files by their number.
                    let mut names = read_dir_sorted(&path)?;
                    names.sort_by_key(|name| name.parse::<u32>().unwrap_or(u32::MAX));
                    Ok(names)
                })
            }),
            open_sync,
            write_sync,
            close_sync,
            exec_file: Rc::new(|file, args| Box::pin(exec_file(file, args, None, EXEC_MAX_BUFFER))),
            exec_kitty: Rc::new(|args, input| Box::pin(async move { kitty(&args, input.as_deref()).await })),
            pidfd_get_fd: pidfd_fn,
        }
    }
}

/// Duplicates `peer_fd` from `peer_pid` via Linux `pidfd_open(2)` and `pidfd_getfd(2)`.
/// Returns owned `File` handles so both descriptors close cleanly on drop.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub fn pidfd_get_fd(peer_pid: u32, peer_fd: u32) -> Option<(std::fs::File, std::fs::File)> {
    use std::os::fd::FromRawFd as _;
    let pid = i32::try_from(peer_pid).ok()?;
    let target_fd = i32::try_from(peer_fd).ok()?;
    if pid <= 0 || target_fd < 0 {
        return None;
    }
    // No used crate exposes Linux pidfd_open / pidfd_getfd; both freshly created fds are wrapped into File immediately.
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, libc::c_long::from(pid), 0 as libc::c_long) } as i32;
    if pidfd < 0 {
        return None;
    }
    let pidfd_file = unsafe { std::fs::File::from_raw_fd(pidfd) };
    let dup_fd = unsafe {
        libc::syscall(
            libc::SYS_pidfd_getfd,
            libc::c_long::from(pidfd),
            libc::c_long::from(target_fd),
            0 as libc::c_long,
        )
    } as i32;
    if dup_fd < 0 {
        drop(pidfd_file);
        return None;
    }
    let dup_file = unsafe { std::fs::File::from_raw_fd(dup_fd) };
    Some((pidfd_file, dup_file))
}

/// Returns true when the registry row represents a native Claude session (not a bridge host or relay).
pub fn is_claude_target(entrypoint: Option<&str>) -> bool {
    !entrypoint.is_some_and(|ep| ep.ends_with("-asb-bridge")) && entrypoint != Some("asb-relay")
}

/// Builds the exact stream-json user turn line (with trailing `\n`, lossless UTF-16 text).
pub fn claude_input_line(text: &Units) -> String {
    let mut part = IndexMap::new();
    part.insert(Units::from("type"), Units::from("text").into());
    part.insert(Units::from("text"), text.clone().into());

    let mut message = IndexMap::new();
    message.insert(Units::from("role"), Units::from("user").into());
    message.insert(Units::from("content"), Lossless::Array(vec![Lossless::Object(part)]));

    let mut origin = IndexMap::new();
    origin.insert(Units::from("kind"), Units::from("human").into());

    let mut root = IndexMap::new();
    root.insert(Units::from("type"), Units::from("user").into());
    root.insert(Units::from("message"), Lossless::Object(message));
    root.insert(Units::from("parent_tool_use_id"), Lossless::Null);
    root.insert(Units::from("session_id"), Units::from("").into());
    root.insert(Units::from("origin"), Lossless::Object(origin));

    let mut line = js::stringify_lossless(&Lossless::Object(root));
    line.push('\n');
    line
}

/// The app gives a desktop session its input as stream-json, but the command line can hide this: with Claude Code 2.1.358 it is only
/// `claude --args-from-env`.
fn is_desktop(entrypoint: Option<&str>) -> bool {
    entrypoint.is_some_and(|entrypoint| entrypoint.starts_with("claude-desktop"))
}

/// Returns true when `argv` contains `--input-format` immediately followed by `stream-json`.
pub fn is_stream_json(argv: &[String]) -> bool {
    argv.windows(2).any(|pair| pair[0] == "--input-format" && pair[1] == "stream-json")
}

fn is_positive_decimal(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty() && matches!(bytes[0], b'1'..=b'9') && bytes[1..].iter().all(u8::is_ascii_digit)
}

fn is_nonneg_decimal(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Finds the peer socket inode for `local_inode` in the output of `ss -xH`.
pub fn parse_ss_peer_inode(output: &str, local_inode: &str) -> Option<String> {
    // JS `\s+`: includes U+FEFF and excludes U+0085.
    static JS_WS: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\s\u{feff}--\u{85}]+"));
    for line in output.split('\n') {
        let trimmed = js::trim(line);
        let fields: Vec<&str> = JS_WS.split(trimmed).collect();
        if fields.len() >= 8 && fields[5] == local_inode && is_positive_decimal(fields[7]) {
            return Some(fields[7].to_owned());
        }
    }
    None
}

/// Parses `tty-index` and the non-blocking flag from a `/proc/<pid>/fdinfo/<fd>` text.
pub fn pty_master_info(fdinfo: &str, non_block_flag: u64) -> Option<PtyMasterInfo> {
    // JS `/m` treats `\n`, `\r`, U+2028, and U+2029 as line boundaries.
    let mut index: Option<&str> = None;
    let mut flags: Option<&str> = None;
    for line in fdinfo.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        if index.is_none()
            && let Some(rest) = line.strip_prefix("tty-index:\t")
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            index = Some(rest);
        }
        if flags.is_none()
            && let Some(rest) = line.strip_prefix("flags:\t")
            && !rest.is_empty()
            && rest.bytes().all(|b| matches!(b, b'0'..=b'7'))
        {
            flags = Some(rest);
        }
    }
    let index = index?;
    let flags_str = flags?;
    let flags_val = u32::from_str_radix(flags_str, 8).ok()?;
    Some(PtyMasterInfo { index: index.to_owned(), non_blocking: (flags_val & (non_block_flag as u32)) != 0 })
}

/// Checks `/proc/<pid>/stat`: the process group (field 5) must be a positive integer equal to the terminal foreground group (field 8).
pub fn in_foreground(stat: &str) -> bool {
    let tail = match stat.rfind(')') {
        Some(i) => stat.get(i + 2..),
        None => stat.get(1..),
    }
    .unwrap_or("");
    let fields: Vec<&str> = tail.split(' ').collect();
    let Some(&pgrp) = fields.get(2) else { return false };
    let Some(&tpgid) = fields.get(5) else { return false };
    is_positive_decimal(pgrp) && pgrp == tpgid
}

fn parse_environ(raw: &str) -> HashMap<String, String> {
    let mut result = HashMap::new();
    for entry in raw.split('\0') {
        let Some(eq) = entry.find('=') else { continue };
        if eq == 0 {
            continue;
        }
        let key = &entry[..eq];
        if matches!(key, "KITTY_LISTEN_ON" | "KITTY_WINDOW_ID" | "TMUX" | "TMUX_PANE") {
            result.insert(key.to_owned(), entry[eq + 1..].to_owned());
        }
    }
    result
}

async fn find_proc_fd<F, Fut>(readdir: &ReaddirFn, readlink: &ReadlinkFn, mut wanted: F) -> Option<(u32, u32)>
where
    F: FnMut(String, String, String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let entries = readdir("/proc".to_owned()).await.ok()?;
    for entry in entries {
        if !is_positive_decimal(&entry) {
            continue;
        }
        let Ok(fds) = readdir(format!("/proc/{entry}/fd")).await else { continue };
        for fd in fds {
            if !is_nonneg_decimal(&fd) {
                continue;
            }
            let Ok(link) = readlink(format!("/proc/{entry}/fd/{fd}")).await else { continue };
            if wanted(link, entry.clone(), fd.clone()).await
                && let (Ok(pid_n), Ok(fd_n)) = (entry.parse::<u32>(), fd.parse::<u32>())
            {
                return Some((pid_n, fd_n));
            }
        }
    }
    None
}

/// A full input stops a write in the middle of its line: the line of another message must not come in between.
static ONE_LINE: Mutex<()> = Mutex::const_new(());

/// Waits until no message is in the middle of its line: a relay that ends must not cut it.
pub(crate) async fn finish_line() {
    drop(ONE_LINE.lock().await);
}

/// Writes the whole payload, and waits up to 3 s for a reader of a full input after the first byte. After the first byte goes out, any error still
/// returns `Sent`.
async fn write_all(fd: i32, payload: &[u8], write: &WriteSyncFn) -> io::Result<ClaudeNativeOutcome> {
    let deadline = Instant::now() + INPUT_TIMEOUT;
    let mut off = 0;
    while off < payload.len() {
        match write(fd, &payload[off..]) {
            Ok(0) => {
                if off == 0 {
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "write zero"));
                }
                return Ok(ClaudeNativeOutcome::Sent);
            }
            Ok(n) => off += n,
            Err(err) if off > 0 && err.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                sleep(INPUT_RETRY_DELAY).await;
            }
            Err(err) => {
                if off == 0 {
                    return Err(err);
                }
                return Ok(ClaudeNativeOutcome::Sent);
            }
        }
    }
    Ok(ClaudeNativeOutcome::Sent)
}

/// Pastes text into a pty master with bracketed paste, retrying `EAGAIN` for up to 3 s, then presses Enter.
async fn paste_to_pty(fd: i32, text: &str, write: &WriteSyncFn) -> io::Result<ClaudeNativeOutcome> {
    let payload = format!("\x1b[200~{}\x1b[201~", text.replace('\t', "    ").replace('\n', "\r")).into_bytes();
    let deadline = Instant::now() + INPUT_TIMEOUT;
    let mut off = 0;
    while off < payload.len() {
        let end = (off + PTY_CHUNK_BYTES).min(payload.len());
        match write(fd, &payload[off..end]) {
            Ok(n) if n > 0 => off += n,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                sleep(INPUT_RETRY_DELAY).await;
            }
            Err(err) => {
                if off == 0 {
                    return Err(err);
                }
                let _ = write(fd, b"\x1b[201~");
                return Ok(ClaudeNativeOutcome::Sent);
            }
            Ok(_) => {
                if off == 0 {
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "write zero"));
                }
                let _ = write(fd, b"\x1b[201~");
                return Ok(ClaudeNativeOutcome::Sent);
            }
        }
    }
    let _ = write(fd, b"\r");
    Ok(ClaudeNativeOutcome::Sent)
}

/// Attempts native input delivery into a Claude Code session with injectable dependencies.
/// Propagates `recheck` errors at pipe/kitty/tmux and converts them to `Fallback` for a socket or a pty.
pub async fn deliver_claude_native_with_deps(
    pid: u32,
    entrypoint: Option<&str>,
    text: Units,
    recheck: Rc<dyn Fn() -> io::Result<bool>>,
    deps: &ClaudeInputDeps,
) -> io::Result<ClaudeNativeOutcome> {
    if deps.platform != Platform::Linux {
        return Ok(ClaudeNativeOutcome::Fallback);
    }

    let Ok(fd0) = (deps.readlink)(format!("/proc/{pid}/fd/0")).await else {
        return Ok(ClaudeNativeOutcome::Fallback);
    };
    let argv: Vec<String> = match (deps.read_file)(format!("/proc/{pid}/cmdline")).await {
        Ok(raw) => raw.split('\0').map(str::to_owned).collect(),
        Err(_) => Vec::new(),
    };

    // `claude --resume` in a terminal of a desktop session has the entrypoint of the app too.
    let has_stream = fd0.starts_with("pipe:[") || fd0.starts_with("socket:[");
    if is_desktop(entrypoint) && has_stream || is_stream_json(&argv) {
        let payload = claude_input_line(&text).into_bytes();
        if fd0.starts_with("pipe:[") {
            let _turn = ONE_LINE.lock().await;
            if !recheck()? {
                return Ok(ClaudeNativeOutcome::TargetChanged);
            }
            let Ok(fd) = (deps.open_sync)(&format!("/proc/{pid}/fd/0")) else {
                return Ok(ClaudeNativeOutcome::Fallback);
            };
            let outcome = write_all(fd, &payload, &deps.write_sync).await.unwrap_or(ClaudeNativeOutcome::Fallback);
            (deps.close_sync)(fd);
            return Ok(outcome);
        }
        if let Some(inode) = fd0.strip_prefix("socket:[").and_then(|s| s.strip_suffix(']'))
            && is_nonneg_decimal(inode)
        {
            let Ok(ss_out) = (deps.exec_file)("ss".to_owned(), vec!["-xH".to_owned()]).await else {
                return Ok(ClaudeNativeOutcome::Fallback);
            };
            let Some(peer_inode) = parse_ss_peer_inode(&ss_out, inode) else {
                return Ok(ClaudeNativeOutcome::Fallback);
            };
            let expected = format!("socket:[{peer_inode}]");
            let Some((peer_pid, peer_fd)) = find_proc_fd(&deps.readdir, &deps.readlink, |link, _, _| {
                let exp = expected.clone();
                async move { link == exp }
            })
            .await
            else {
                return Ok(ClaudeNativeOutcome::Fallback);
            };
            let Some(fds) = (deps.pidfd_get_fd)(peer_pid, peer_fd) else {
                return Ok(ClaudeNativeOutcome::Fallback);
            };
            let _turn = ONE_LINE.lock().await;
            let outcome = match recheck() {
                Ok(false) => ClaudeNativeOutcome::TargetChanged,
                Ok(true) => {
                    write_all(fds.dup_fd, &payload, &deps.write_sync).await.unwrap_or(ClaudeNativeOutcome::Fallback)
                }
                Err(_) => ClaudeNativeOutcome::Fallback,
            };
            (deps.close_sync)(fds.dup_fd);
            (deps.close_sync)(fds.pidfd);
            return Ok(outcome);
        }
        return Ok(ClaudeNativeOutcome::Fallback);
    }

    if fd0.starts_with("/dev/pts/") || fd0.starts_with("/dev/tty") {
        let clean = typed_agy_text(&text.to_string_lossy(), true);
        if clean.is_empty() {
            return Ok(ClaudeNativeOutcome::Fallback);
        }
        let Ok(raw_env) = (deps.read_file)(format!("/proc/{pid}/environ")).await else {
            return Ok(ClaudeNativeOutcome::Fallback);
        };
        let env = parse_environ(&raw_env);

        let listen_on = env.get("KITTY_LISTEN_ON").map(String::as_str).unwrap_or("");
        let window_id = env.get("KITTY_WINDOW_ID").map(String::as_str).unwrap_or("");
        if listen_on.starts_with("unix:/") && is_kitty_listen_on(listen_on) && is_digits(window_id, 10) {
            if !recheck()? {
                return Ok(ClaudeNativeOutcome::TargetChanged);
            }
            let send_text_args = vec![
                "@".to_owned(),
                "--to".to_owned(),
                listen_on.to_owned(),
                "send-text".to_owned(),
                "--match".to_owned(),
                format!("id:{window_id}"),
                "--bracketed-paste=auto".to_owned(),
                "--stdin".to_owned(),
            ];
            if (deps.exec_kitty)(send_text_args, Some(clean.replace('\t', "    "))).await.is_err() {
                return Ok(ClaudeNativeOutcome::Fallback);
            }
            let send_key_args = vec![
                "@".to_owned(),
                "--to".to_owned(),
                listen_on.to_owned(),
                "send-key".to_owned(),
                "--match".to_owned(),
                format!("id:{window_id}"),
                "enter".to_owned(),
            ];
            let _ = (deps.exec_kitty)(send_key_args, None).await;
            return Ok(ClaudeNativeOutcome::Sent);
        }

        let tmux = env.get("TMUX").map(String::as_str).unwrap_or("");
        let pane = env.get("TMUX_PANE").map(String::as_str).unwrap_or("");
        if !tmux.is_empty() && pane.strip_prefix('%').is_some_and(is_nonneg_decimal) {
            if !recheck()? {
                return Ok(ClaudeNativeOutcome::TargetChanged);
            }
            let name = format!("asb-phone-{}", random_hex(4));
            let set_res = (deps.exec_file)(
                "tmux".to_owned(),
                vec!["set-buffer".into(), "-b".into(), name.clone(), "--".into(), clean.clone()],
            )
            .await;
            let paste_res = if set_res.is_ok() {
                (deps.exec_file)(
                    "tmux".to_owned(),
                    vec![
                        "paste-buffer".into(),
                        "-p".into(),
                        "-d".into(),
                        "-b".into(),
                        name.clone(),
                        "-t".into(),
                        pane.to_owned(),
                    ],
                )
                .await
            } else {
                Err(io::Error::other("set-buffer failed"))
            };
            if paste_res.is_err() {
                let _ = (deps.exec_file)("tmux".to_owned(), vec!["delete-buffer".into(), "-b".into(), name]).await;
                return Ok(ClaudeNativeOutcome::Fallback);
            }
            let _ = (deps.exec_file)(
                "tmux".to_owned(),
                vec!["send-keys".into(), "-t".into(), pane.to_owned(), "Enter".into()],
            )
            .await;
            return Ok(ClaudeNativeOutcome::Sent);
        }

        let Some(pts) = fd0.strip_prefix("/dev/pts/").filter(|s| is_nonneg_decimal(s)) else {
            return Ok(ClaudeNativeOutcome::Fallback);
        };
        let Ok(stat) = (deps.read_file)(format!("/proc/{pid}/stat")).await else {
            return Ok(ClaudeNativeOutcome::Fallback);
        };
        if !in_foreground(&stat) {
            return Ok(ClaudeNativeOutcome::Fallback);
        }
        let non_block = deps.non_block_flag;
        let read_file = Rc::clone(&deps.read_file);
        let pts_owned = pts.to_owned();
        let Some((holder_pid, holder_fd)) = find_proc_fd(&deps.readdir, &deps.readlink, |link, hpid, hfd| {
            let rf = Rc::clone(&read_file);
            let pts_c = pts_owned.clone();
            async move {
                if link != "/dev/ptmx" && link != "/dev/pts/ptmx" {
                    return false;
                }
                let Ok(info) = rf(format!("/proc/{hpid}/fdinfo/{hfd}")).await else { return false };
                pty_master_info(&info, non_block).is_some_and(|m| m.index == pts_c)
            }
        })
        .await
        else {
            return Ok(ClaudeNativeOutcome::Fallback);
        };
        let Some(fds) = (deps.pidfd_get_fd)(holder_pid, holder_fd) else {
            return Ok(ClaudeNativeOutcome::Fallback);
        };
        let copy_info = (deps.read_file)(format!("/proc/self/fdinfo/{}", fds.dup_fd))
            .await
            .ok()
            .and_then(|raw| pty_master_info(&raw, non_block));
        let outcome = if copy_info.is_none_or(|c| c.index != pts || !c.non_blocking) {
            ClaudeNativeOutcome::Fallback
        } else {
            match recheck() {
                Ok(false) => ClaudeNativeOutcome::TargetChanged,
                Ok(true) => {
                    paste_to_pty(fds.dup_fd, &clean, &deps.write_sync).await.unwrap_or(ClaudeNativeOutcome::Fallback)
                }
                Err(_) => ClaudeNativeOutcome::Fallback,
            }
        };
        (deps.close_sync)(fds.dup_fd);
        (deps.close_sync)(fds.pidfd);
        return Ok(outcome);
    }

    Ok(ClaudeNativeOutcome::Fallback)
}

/// Attempts native input delivery into a Claude Code session using production Linux system dependencies.
pub async fn deliver_claude_native(
    pid: u32,
    entrypoint: Option<&str>,
    text: Units,
    recheck: Rc<dyn Fn() -> io::Result<bool>>,
) -> io::Result<ClaudeNativeOutcome> {
    let deps = ClaudeInputDeps::default_system();
    deliver_claude_native_with_deps(pid, entrypoint, text, recheck, &deps).await
}
