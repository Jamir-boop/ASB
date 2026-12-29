//! The parts of the peer transport that differ on Windows. Windows has no user IDs or mode bits, and no Unix socket files for Claude: it uses
//! `cc-msg` named pipes, a key file for each process, and an `auth` line.
//!
//! The readers of `asb_core::claude::registry` have the rules of the engine. These have the ones of the Bridge (sizes, owners, error texts).

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::sync::LazyLock;

use asb_core::js::{self, Lossless};
use asb_core::path::{basename, dirname, is_absolute, join};
use asb_core::platform::{Env, Platform};
use asb_core::process::random_hex;
use asb_core::runtime_text::{SystemCall as _, bun, read_text_of, uninterrupted};
use asb_core::safe_file::{close_file, open_no_follow, owned};
use asb_core::{folder, safe_file};
use regex::Regex;
use sha2::{Digest as _, Sha256};

use crate::zod::pattern;

const PIPE: &str = r"\\.\pipe\";
/// Claude's rule for a Windows messaging address.
static PEER_PIPE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?i-u:\\\\\.\\pipe\\(?:LOCAL\\)?cc-msg-[0-9a-f]{32})$"));
/// The pipe of the outbound server of a receiver (`outbox_path`).
static OUT_PIPE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\\\\\.\\pipe\\LOCAL\\asb-out-[0-9a-f]{32}$"));
pub const CODEX_PIPE: &str = r"\\.\pipe\codex-ipc";

/// `JSON.parse(text)`, with the error text of Bun.
pub fn parse_json(text: &str) -> io::Result<Lossless> {
    js::read_lossless(text).map_err(|_| io::Error::other(bun::json_message(text)))
}

/// The JSON of a regular file of this user with at most `max_bytes`, not through a link.
pub fn owned_json(path: &str, max_bytes: u64, platform: Platform) -> io::Result<Lossless> {
    let refused = || Err(io::Error::other("Invalid local metadata file"));
    // Windows has no `O_NOFOLLOW`; a junction is a symbolic link to `lstat`.
    if platform.is_windows() {
        let info = uninterrupted(|| fs::symlink_metadata(path)).with_path("lstat", path)?;
        if !info.is_file() || info.len() > max_bytes {
            return refused();
        }
    }
    let file = open_no_follow(path, platform)?;
    let info = uninterrupted(|| file.metadata()).with_call("fstat")?;
    if !info.is_file() || info.len() > max_bytes || !owned(&info, platform) {
        return refused();
    }
    parse_json(&read_text_of(file)?)
}

/// A folder of this user, not a link, that no other user can open.
pub fn private_directory(path: &str, platform: Platform) -> io::Result<()> {
    let info = uninterrupted(|| fs::symlink_metadata(path)).with_path("lstat", path)?;
    if !info.is_dir() || !owned(&info, platform) || (!platform.is_windows() && safe_file::mode(&info) & 0o077 != 0) {
        return Err(io::Error::other("Socket/state directory must be private and owned by the current user"));
    }
    Ok(())
}

/// The socket folder of a plugin receiver: the runtime folder, else a private folder in `/tmp`.
pub fn bridge_socket_directory(env: &Env) -> io::Result<String> {
    let make = |directory: String| {
        bun::create_private_dir(&directory)?;
        private_directory(&directory, Platform::CURRENT)?;
        Ok(directory)
    };
    let runtime_folder = env.get("XDG_RUNTIME_DIR").map_or("/tmp", String::as_str);
    make(join(&[runtime_folder, "asb-bridge-socks"]))
        .or_else(|_: io::Error| make(format!("/tmp/asb-bridge-socks-{}", user_id())))
}

/// `process.getuid?.() ?? 0`
pub(crate) fn user_id() -> u32 {
    #[cfg(unix)]
    return rustix::process::getuid().as_raw();
    #[cfg(not(unix))]
    0
}

/// A Unix socket of this user, in a private folder, that no other user can open.
pub fn check_socket(path: &str) -> io::Result<()> {
    if !is_absolute(path) || path.split('/').any(|part| part == "..") {
        return Err(io::Error::other("Invalid socket path"));
    }
    private_directory(dirname(path), Platform::CURRENT)?;
    let info = uninterrupted(|| fs::symlink_metadata(path)).with_path("lstat", path)?;
    #[cfg(unix)]
    let is_socket = std::os::unix::fs::FileTypeExt::is_socket(&info.file_type());
    #[cfg(not(unix))]
    let is_socket = false;
    if !is_socket || !owned(&info, Platform::CURRENT) || safe_file::mode(&info) & 0o077 != 0 {
        return Err(invalid_peer_socket());
    }
    Ok(())
}

fn invalid_peer_socket() -> io::Error {
    io::Error::other("Invalid peer socket")
}

/// The messaging address of a registry row.
pub fn check_peer_socket(path: &str, platform: Platform) -> io::Result<()> {
    if !platform.is_windows() {
        return check_socket(path);
    }
    if PEER_PIPE.is_match(path) { Ok(()) } else { Err(invalid_peer_socket()) }
}

/// The app-server socket of Codex. On Windows it is a reparse point that only a listing of its folder sees.
pub fn check_socket_file(path: &str, platform: Platform) -> io::Result<()> {
    if !platform.is_windows() {
        return check_socket(path);
    }
    let folder = dirname(path);
    private_directory(folder, platform)?;
    let entries = folder::read_dir_entries(folder)?;
    match entries.iter().find(|entry| entry.name == basename(path)) {
        None => Err(io::Error::new(io::ErrorKind::NotFound, format!("Socket not found: {path}"))),
        Some(entry) if entry.file_type.is_dir() => Err(io::Error::other("Invalid socket path")),
        Some(_) => Ok(()),
    }
}

pub(crate) fn unverified_process() -> io::Error {
    io::Error::other("Cannot verify receiver process")
}

/// Checks whether `pid` exists as `process.kill(pid, 0)` does in Bun: rejects values outside signed 32-bit range
/// with Bun's exact `ERR_INVALID_ARG_TYPE` text, tests signed `i32` (including negative process-group PIDs via
/// `rustix::process::test_kill_process_group`) with signal 0 on Unix, and returns `Err((code, message))` on failure.
#[cfg(unix)]
pub(crate) fn check_pid_i64(pid: i64) -> Result<(), (String, String)> {
    let Ok(raw) = i32::try_from(pid) else {
        return Err((
            "ERR_INVALID_ARG_TYPE".into(),
            format!("The \"pid\" argument must be of type number. Received type number ({pid})"),
        ));
    };
    let res = match raw {
        0 => rustix::process::test_kill_current_process_group(),
        -1 => Ok(()),
        i32::MIN => return Err(("ESRCH".into(), bun::kill_message("ESRCH"))),
        n if n > 0 => rustix::process::test_kill_process(rustix::process::Pid::from_raw(n).expect("positive pid")),
        n => rustix::process::test_kill_process_group(rustix::process::Pid::from_raw(-n).expect("positive pgid")),
    };
    res.map_err(|errno| {
        let code = asb_core::process::error_code(&errno.into());
        let msg = bun::kill_message(&code);
        (code, msg)
    })
}

#[cfg(not(unix))]
pub(crate) fn check_pid_i64(pid: i64) -> Result<(), (String, String)> {
    let Ok(raw) = i32::try_from(pid) else {
        return Err((
            "ERR_INVALID_ARG_TYPE".into(),
            format!("The \"pid\" argument must be of type number. Received type number ({pid})"),
        ));
    };
    if raw < 0 {
        return Err(("ESRCH".into(), bun::kill_message("ESRCH")));
    }
    match asb_core::process::pid_error(raw as u32) {
        None => Ok(()),
        Some(code) => {
            let msg = bun::kill_message(&code);
            Err((code, msg))
        }
    }
}

/// The start time of a process as Claude records it: field 22 of `/proc/<pid>/stat`, the creation time on Windows, `ps lstart` on macOS. Unlike
/// `asb_core::process::process_start`, it also reads a process that ended or that another user has.
pub async fn process_start(pid: u32) -> io::Result<String> {
    process_start_i64(i64::from(pid)).await
}

pub(crate) async fn process_start_i64(pid: i64) -> io::Result<String> {
    #[cfg(windows)]
    {
        let Ok(pid_u32) = u32::try_from(pid) else {
            return Err(unverified_process());
        };
        crate::pipe_proof::process_creation_time(&crate::pipe_proof::System, pid_u32)
    }
    #[cfg(target_os = "linux")]
    {
        let text = asb_core::runtime_text::read_text(format!("/proc/{pid}/stat"))?;
        let start = text.rsplit(") ").next().and_then(|fields| fields.split(' ').nth(19));
        start.filter(|start| !start.is_empty()).map(str::to_owned).ok_or_else(unverified_process)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        use asb_core::process::{Input, RunOptions, run_command};
        let mut env = asb_core::platform::current_env();
        env.extend([("LC_ALL".into(), "C".into()), ("TZ".into(), "UTC".into())]);
        let run = move || {
            let options = RunOptions { env: Some(&env), input: Input::Empty, ..RunOptions::default() };
            run_command("ps", &["-o", "lstart=", "-p", &pid.to_string()], &options)
        };
        let output = tokio::task::spawn_blocking(run).await.ok().and_then(Result::ok);
        let start = output.map(|output| js::trim(&output.stdout).to_owned());
        start.filter(|start| !start.is_empty()).ok_or_else(unverified_process)
    }
}

/// `execFile` of the Bridge with its time limit. As there, a program that ends well after its SIGTERM is no error.
pub(crate) async fn exec_file(
    program: String,
    args: Vec<String>,
    input: Option<String>,
    max_buffer: usize,
) -> io::Result<String> {
    use asb_core::process::{ErrorForm, Input, RunOptions, run_command};
    let run = move || {
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        let options = RunOptions {
            input: input.as_deref().map_or(Input::Open, Input::Text),
            timeout: Some(std::time::Duration::from_secs(3)),
            max_buffer,
            errors: ErrorForm::BunExecFile,
            ..RunOptions::default()
        };
        run_command(&program, &args, &options).map(|output| output.stdout).map_err(io::Error::other)
    };
    tokio::task::spawn_blocking(run).await?
}

/// `peerAddress` gives a pipe that a proof can open: the inbox or the outbox of a receiver.
pub(crate) fn is_provable_pipe(path: &str) -> bool {
    PEER_PIPE.is_match(path) || OUT_PIPE.is_match(path)
}

/// The `pidDomain` of a registry row and a key file; Linux has none.
pub fn pid_domain(platform: Platform) -> Option<String> {
    match platform {
        Platform::Windows => Some(format!("win32:{}", host_name().to_lowercase())),
        Platform::MacOs => Some("darwin".into()),
        Platform::Linux => None,
    }
}

/// `os.hostname()`
fn host_name() -> String {
    #[cfg(unix)]
    return rustix::system::uname().nodename().to_string_lossy().into_owned();
    #[cfg(windows)]
    crate::pipe_proof::host_name()
}

/// The path of a new inbox: `file_name` in `directory`, or a new pipe name.
pub fn inbox_path(directory: &str, file_name: Option<&str>, platform: Platform) -> String {
    if platform.is_windows() {
        return format!(r"{PIPE}LOCAL\cc-msg-{}", random_hex(16));
    }
    join(&[directory, file_name.unwrap_or(&format!("{}.sock", std::process::id()))])
}

/// The path of the outbound server next to an inbox.
pub fn outbox_path(inbox: &str, platform: Platform) -> io::Result<String> {
    if !platform.is_windows() {
        return Ok(inbox.strip_suffix(".sock").map_or_else(|| inbox.to_owned(), |path| format!("{path}.out")));
    }
    if !PEER_PIPE.is_match(inbox) {
        return Err(invalid_peer_socket());
    }
    Ok(format!(r"{PIPE}LOCAL\asb-out-{}", inbox[inbox.len() - 32..].to_lowercase()))
}

pub(crate) fn hex(bytes: impl IntoIterator<Item = u8>) -> String {
    bytes.into_iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The name of the key file of a row. For a pipe, Claude hashes `\\.\pipe\` and the lower-case pipe name; a socket path is hashed as it is.
pub fn key_name(pid: u32, socket_path: &str) -> String {
    let name = socket_path.split_at_checked(PIPE.len()).filter(|(start, _)| start.eq_ignore_ascii_case(PIPE));
    let hash = match name {
        Some((_, name)) => Sha256::digest(format!("{PIPE}{}", name.to_lowercase())),
        None => Sha256::digest(socket_path),
    };
    format!("{pid}.{}.key", hex(hash))
}

/// `writeFileSync(path, text, { flag: 'wx', mode: 0o600 })`. A write that fails leaves the file, as in the baseline.
pub fn write_new_file(path: &str, text: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).with_path("open", path)?;
    let written = file.write_all(text.as_bytes()).with_call("write");
    written.and(close_file(file))
}

pub(crate) fn rename(from: &str, to: &str) -> io::Result<()> {
    uninterrupted(|| fs::rename(from, to)).with_paths("rename", from, to)
}

pub(crate) fn unlink(path: &str) -> io::Result<()> {
    uninterrupted(|| fs::remove_file(path)).with_path("unlink", path)
}
