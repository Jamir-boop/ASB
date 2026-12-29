//! Engine runtime metadata (`service.json`), quit marker (`stopped.json`), and local HTTP client
//! (port of `scripts/asb-instance.mjs`). Shared by `asb-engine::connector` and `asb`.

use std::fmt;
use std::fs::{self, Metadata};
use std::future::Future;
use std::io::{self, Read, Write};
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::path::{posix, win32};
use asb_core::platform::{Env, Platform, env_text};
use asb_core::platform_paths::runtime_dir;
use asb_core::process::{RunOptions, Runner, error_code, pid_error, random_hex};
use asb_core::runtime_text::{self, SystemCall as _, uninterrupted};
use asb_core::safe_file::{TemporaryFile, close_file, create_dir, create_private_dir, mode, open_no_follow, set_mode};
use hyper::body::Bytes;
use sha2::{Digest, Sha256};

use crate::http::{Call, ClientError, Limits, Target, send};

pub const RUNTIME_SCHEMA: u32 = 1;
pub const MAX_RUNTIME_BYTES: usize = 4096;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);
pub const RUNTIME_DIR_MODE: u32 = 0o700;
pub const RUNTIME_FILE_MODE: u32 = 0o600;

/// Validated `service.json` metadata of a running ASB engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceRuntime {
    pub pid: u32,
    pub port: u16,
    pub source_token: String,
}

/// Validated `stopped.json` quit marker written by an explicit stop request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuitMarker {
    pub schema: u32,
    pub token: String,
}

/// Result of `prepare_instance_runtime`, passed to `publish_instance_runtime`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedRuntime {
    pub directory: String,
    pub file: String,
    pub previous: Option<Vec<u8>>,
    pub platform: Platform,
}

/// Test hooks for runtime file validation and preparation (custom UID and PID probe).
#[derive(Default)]
pub struct RuntimeHooks<'a> {
    /// Expected owner UID on Unix; `None` uses the current process UID (`getuid()`).
    pub own_uid: Option<u32>,
    /// Override for `pid_error(pid)` (`None` means alive, `Some("ESRCH")` dead, `Some("EPERM")` denied).
    pub pid_error: Option<&'a (dyn Fn(u32) -> Option<String> + Sync)>,
}

/// Options for `request_instance`.
#[derive(Clone, Debug)]
pub struct RequestOptions {
    pub method: &'static str,
    pub body: Option<Lossless>,
    pub headers: Vec<(&'static str, String)>,
    pub timeout: Duration,
    pub max_bytes: usize,
}

impl Default for RequestOptions {
    fn default() -> Self {
        Self { method: "GET", body: None, headers: Vec::new(), timeout: DEFAULT_TIMEOUT, max_bytes: MAX_RESPONSE_BYTES }
    }
}

/// Parsed JSON reply from `request_instance`.
#[derive(Clone, Debug, PartialEq)]
pub struct InstanceReply {
    pub status_code: u16,
    pub body: Lossless,
}

/// One of the five fixed errors of `requestInstance`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceError {
    pub message: &'static str,
}

impl InstanceError {
    pub const TIMEOUT: Self = Self { message: "The running ASB instance did not reply in time." };
    pub const TOO_LARGE: Self = Self { message: "The running ASB instance sent too much data." };
    pub const READ_FAILED: Self = Self { message: "Cannot read the running ASB instance response." };
    pub const INVALID_JSON: Self = Self { message: "The running ASB instance sent invalid JSON." };
    pub const CONNECT_FAILED: Self = Self { message: "Cannot connect to the running ASB instance." };
}

impl fmt::Display for InstanceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message)
    }
}

impl std::error::Error for InstanceError {}

fn join(platform: Platform, dir: &str, name: &str) -> String {
    if platform.is_windows() { win32::join(&[dir, name]) } else { posix::join(&[dir, name]) }
}

fn dirname(platform: Platform, file: &str) -> &str {
    if platform.is_windows() { win32::dirname(file) } else { posix::dirname(file) }
}

/// `instanceRuntimePath(env, platform)`
pub fn service_runtime_path(env: &Env, platform: Platform, home: &str) -> String {
    join(platform, &runtime_dir(env, platform, home), "service.json")
}

/// Path to `stopped.json` next to `service.json`.
pub fn quit_marker_path(env: &Env, platform: Platform, home: &str) -> String {
    join(platform, &runtime_dir(env, platform, home), "stopped.json")
}

/// `protectWindowsFolder(folder, { env, execFile, log })`: restricts the runtime folder ACL to the current user via `icacls`.
pub fn protect_windows_folder(folder: &str, env: &Env, run: Runner<'_>, log: impl Fn(&str)) -> bool {
    let user = env_text(env, "USERNAME");
    if user.is_empty() {
        log(&format!("ASB cannot limit {folder} to this user: USERNAME is not set."));
        return false;
    }
    let domain = env_text(env, "USERDOMAIN");
    let account = if domain.is_empty() { user.to_owned() } else { format!("{domain}\\{user}") };
    let grant = format!("{account}:(OI)(CI)F");
    let options = RunOptions { windows_hide: true, ..RunOptions::default() };
    match run("icacls", &[folder, "/inheritance:r", "/grant:r", &grant], &options) {
        Ok(_) => true,
        Err(error) => {
            log(&format!("ASB cannot limit {folder} to this user: {}", error.message));
            false
        }
    }
}

/// `validRuntime(value)`
pub fn valid_runtime(value: &Lossless) -> Option<ServiceRuntime> {
    let Lossless::Object(map) = value else { return None };
    if map.len() != 4 {
        return None;
    }
    let mut keys: Vec<&Units> = map.keys().collect();
    keys.sort_by(|left, right| left.as_slice().cmp(right.as_slice()));
    let expected = [Units::from("pid"), Units::from("port"), Units::from("schema"), Units::from("sourceToken")];
    if keys.len() != expected.len() || !keys.iter().zip(&expected).all(|(left, right)| *left == right) {
        return None;
    }
    if !matches!(map.get(&Units::from("schema")), Some(Lossless::Number(value)) if *value == f64::from(RUNTIME_SCHEMA))
    {
        return None;
    }
    let pid = match map.get(&Units::from("pid")) {
        Some(Lossless::Number(value)) if is_safe_integer(*value) && *value > 0.0 && *value <= 2_147_483_647.0 => {
            *value as u32
        }
        _ => return None,
    };
    let port = match map.get(&Units::from("port")) {
        Some(Lossless::Number(value)) if is_safe_integer(*value) && (1.0..=65535.0).contains(value) => *value as u16,
        _ => return None,
    };
    let source_token = match map.get(&Units::from("sourceToken")) {
        Some(Lossless::String(units)) if is_hex_64(units) => units.to_string_lossy(),
        _ => return None,
    };
    Some(ServiceRuntime { pid, port, source_token })
}

/// `validQuitMarker(value)`: accepts both `{ schema, token }` and the 1.11.0 `{ pid, schema, token }` form.
pub fn valid_quit_marker(value: &Lossless) -> Option<QuitMarker> {
    let Lossless::Object(map) = value else { return None };
    let mut keys: Vec<&Units> = map.keys().collect();
    keys.sort_by(|left, right| left.as_slice().cmp(right.as_slice()));
    let short = [Units::from("schema"), Units::from("token")];
    let legacy = [Units::from("pid"), Units::from("schema"), Units::from("token")];
    let matches_keys = |expected: &[Units]| {
        keys.len() == expected.len() && keys.iter().zip(expected).all(|(left, right)| *left == right)
    };
    if !matches_keys(&short) && !matches_keys(&legacy) {
        return None;
    }
    if !matches!(map.get(&Units::from("schema")), Some(Lossless::Number(value)) if *value == f64::from(RUNTIME_SCHEMA))
    {
        return None;
    }
    let token = match map.get(&Units::from("token")) {
        Some(Lossless::String(units)) if is_hex_64(units) => units.to_string_lossy(),
        _ => return None,
    };
    Some(QuitMarker { schema: RUNTIME_SCHEMA, token })
}

fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

fn is_hex_64(units: &Units) -> bool {
    units.len() == 64 && units.as_slice().iter().all(|unit| matches!(*unit, 0x30..=0x39 | 0x61..=0x66))
}

#[cfg(unix)]
fn owned_by(info: &Metadata, platform: Platform, own_uid: Option<u32>) -> bool {
    use std::os::unix::fs::MetadataExt;
    if platform.is_windows() {
        return true;
    }
    let expected = own_uid.unwrap_or_else(|| rustix::process::getuid().as_raw());
    info.uid() == expected
}

#[cfg(not(unix))]
fn owned_by(_info: &Metadata, _platform: Platform, _own_uid: Option<u32>) -> bool {
    true
}

/// Reads a private runtime file (`service.json` or `stopped.json`) with folder, owner, mode, symlink, non-blocking, and 4096-byte checks.
pub fn runtime_contents(file: &str, platform: Platform, own_uid: Option<u32>) -> io::Result<Vec<u8>> {
    let win32 = platform.is_windows();
    let parent = dirname(platform, file);
    let folder = uninterrupted(|| fs::symlink_metadata(parent)).with_path("lstat", parent)?;
    if !folder.is_dir()
        || !owned_by(&folder, platform, own_uid)
        || (!win32 && mode(&folder) & 0o777 != RUNTIME_DIR_MODE)
    {
        return Err(io::Error::other("Unsafe ASB runtime folder."));
    }
    if win32 {
        let link_info = uninterrupted(|| fs::symlink_metadata(file)).with_path("lstat", file)?;
        if link_info.is_symlink() {
            return Err(io::Error::other("Unsafe ASB runtime file."));
        }
        // Avoid hanging on a named pipe when testing Windows rules on Unix (D-32).
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            if link_info.file_type().is_fifo() {
                return Err(io::Error::other("Unsafe ASB runtime file."));
            }
        }
    }
    let handle = open_no_follow(file, platform)?;
    let read_result = (|| -> io::Result<Vec<u8>> {
        let info = uninterrupted(|| handle.metadata()).with_call("fstat")?;
        if !info.is_file()
            || !owned_by(&info, platform, own_uid)
            || (!win32 && mode(&info) & 0o777 != RUNTIME_FILE_MODE)
            || info.len() > MAX_RUNTIME_BYTES as u64
        {
            return Err(io::Error::other("Unsafe ASB runtime file."));
        }
        let mut bytes = Vec::new();
        (&handle).take((MAX_RUNTIME_BYTES + 1) as u64).read_to_end(&mut bytes).with_call("read")?;
        if bytes.len() > MAX_RUNTIME_BYTES {
            return Err(io::Error::other("ASB runtime file is too large."));
        }
        Ok(bytes)
    })();
    let close_result = close_file(handle);
    match read_result {
        Ok(bytes) => close_result.map(|()| bytes),
        Err(error) => Err(error),
    }
}

/// `prepareInstanceRuntime`: validates the runtime root and folder, handles fallback, and rejects a malformed or active runtime file.
pub async fn prepare_instance_runtime<F, Fut>(
    env: &Env,
    platform: Platform,
    home: &str,
    answers: Option<F>,
    hooks: &RuntimeHooks<'_>,
) -> io::Result<PreparedRuntime>
where
    F: FnOnce(ServiceRuntime) -> Fut,
    Fut: Future<Output = bool>,
{
    let win32 = platform.is_windows();
    let file = service_runtime_path(env, platform, home);
    let directory = dirname(platform, &file).to_owned();
    let fallback = !win32 && !posix::is_absolute(env_text(env, "XDG_RUNTIME_DIR"));
    let root_path = if win32 || fallback {
        dirname(platform, &directory).to_owned()
    } else {
        env_text(env, "XDG_RUNTIME_DIR").to_owned()
    };
    if win32 {
        create_dir(&root_path, 0o777)?;
    }
    if fallback {
        let _ = create_private_dir(&root_path);
    }
    let root_info = uninterrupted(|| fs::symlink_metadata(&root_path)).ok();
    if !root_info.as_ref().is_some_and(|info| info.is_dir() && owned_by(info, platform, hooks.own_uid)) {
        let message = if win32 {
            "ASB will not use a linked or missing LOCALAPPDATA\\asb folder.".to_owned()
        } else {
            format!("ASB will not use a missing, linked, or foreign runtime folder: {root_path}")
        };
        return Err(io::Error::other(message));
    }
    let previous_directory = match uninterrupted(|| fs::symlink_metadata(&directory)) {
        Ok(info) => Some(info),
        Err(error) if error_code(&error) == "ENOENT" => None,
        Err(error) => return Err(error).with_path("lstat", &directory),
    };
    if let Some(info) = &previous_directory
        && (!info.is_dir() || !owned_by(info, platform, hooks.own_uid))
    {
        return Err(io::Error::other("ASB will not use a linked or foreign runtime folder."));
    }
    create_private_dir(&directory)?;
    if !win32 && previous_directory.as_ref().is_some_and(|info| mode(info) & 0o777 != RUNTIME_DIR_MODE) {
        match uninterrupted(|| fs::symlink_metadata(&file)) {
            Ok(_) => {
                return Err(io::Error::other(
                    "ASB kept an invalid service.json. Check its runtime folder permissions.",
                ));
            }
            Err(error) if error_code(&error) == "ENOENT" => {}
            Err(error) => return Err(error).with_path("lstat", &file),
        }
    }
    if !win32 {
        set_mode(&directory, RUNTIME_DIR_MODE)?;
    }
    let previous = match runtime_contents(&file, platform, hooks.own_uid) {
        Ok(bytes) => Some(bytes),
        Err(error) if error_code(&error) == "ENOENT" => None,
        Err(_) => return Err(io::Error::other("ASB kept an invalid service.json. Remove it before starting ASB.")),
    };
    if let Some(bytes) = &previous {
        let text = String::from_utf8_lossy(bytes);
        let saved = js::parse_lossless(&text)
            .ok()
            .and_then(|value| valid_runtime(&value))
            .ok_or_else(|| io::Error::other("ASB kept an invalid service.json. Remove it before starting ASB."))?;
        let pid_check = hooks.pid_error.unwrap_or(&pid_error);
        let (alive, denied) = match pid_check(saved.pid) {
            None => (true, false),
            Some(code) if code == "ESRCH" => (false, false),
            Some(code) if code == "EPERM" => (true, true),
            Some(code) => return Err(io::Error::other(format!("kill {code}"))),
        };
        if alive {
            let active = if !win32 && !fallback && !denied {
                true
            } else {
                match answers {
                    Some(check) => check(saved).await,
                    None => service_answers(&saved).await,
                }
            };
            if active {
                return Err(io::Error::other("The ASB runtime file belongs to a running process."));
            }
        }
    }
    Ok(PreparedRuntime { directory, file, previous, platform })
}

/// `serviceAnswers(runtime)`: verifies the engine responds at `GET /api/service` with `service === true` and matching `pid`.
pub async fn service_answers(runtime: &ServiceRuntime) -> bool {
    let options = RequestOptions { max_bytes: MAX_RUNTIME_BYTES, ..RequestOptions::default() };
    request_instance(runtime, "/api/service", options).await.is_ok_and(|reply| {
        reply.status_code == 200
            && reply.body.get("service") == Some(&Lossless::Bool(true))
            && matches!(reply.body.get("pid"), Some(Lossless::Number(pid)) if *pid == f64::from(runtime.pid))
    })
}

/// `publishInstanceRuntime`: writes `service.json` atomically via `link` (if new) or compare-and-`rename` (if replacing).
pub fn publish_instance_runtime(
    prepared: &PreparedRuntime,
    runtime: &ServiceRuntime,
    own_uid: Option<u32>,
) -> io::Result<()> {
    let payload = format!(
        "{{\"schema\":{RUNTIME_SCHEMA},\"pid\":{},\"port\":{},\"sourceToken\":\"{}\"}}\n",
        runtime.pid, runtime.port, runtime.source_token
    );
    let temp = format!("{}.{}.tmp", prepared.file, random_hex(6));
    let result = (|| -> io::Result<()> {
        let temporary = TemporaryFile::create(&temp, RUNTIME_FILE_MODE, |handle| handle.write_all(payload.as_bytes()))?;
        match &prepared.previous {
            None => uninterrupted(|| fs::hard_link(temporary.path(), &prepared.file)).with_paths(
                "link",
                temporary.path(),
                &prepared.file,
            ),
            Some(previous) => {
                let current = runtime_contents(&prepared.file, prepared.platform, own_uid)?;
                if current != *previous {
                    return Err(io::Error::other("ASB kept a runtime file that changed during startup."));
                }
                temporary.rename_to(&prepared.file)
            }
        }
    })();
    runtime_text::remove_file(&temp)?;
    result
}

/// `removeInstanceRuntime`: deletes `service.json` only if it is still valid and matches both `pid` and `source_token`.
pub fn remove_instance_runtime(
    file: &str,
    pid: u32,
    source_token: &str,
    platform: Platform,
    own_uid: Option<u32>,
) -> io::Result<()> {
    let existing = runtime_contents(file, platform, own_uid)
        .ok()
        .and_then(|bytes| js::parse_lossless(&String::from_utf8_lossy(&bytes)).ok())
        .and_then(|value| valid_runtime(&value));
    let Some(existing) = existing else { return Ok(()) };
    if existing.pid != pid || existing.source_token != source_token {
        return Ok(());
    }
    runtime_text::remove_known_file(file)
}

/// `writeQuitMarker`: atomically writes `stopped.json` with mode 0600 and the SHA-256 hex digest of `token`.
pub fn write_quit_marker(file: &str, token: &str) -> io::Result<()> {
    let digest = sha256_hex(token.as_bytes());
    let payload = format!("{{\"schema\":{RUNTIME_SCHEMA},\"token\":\"{digest}\"}}\n");
    let temp = format!("{file}.{}.tmp", random_hex(6));
    let result = TemporaryFile::create(&temp, RUNTIME_FILE_MODE, |handle| handle.write_all(payload.as_bytes()))
        .and_then(|temporary| temporary.rename_to(file));
    runtime_text::remove_file(&temp)?;
    result
}

/// `readQuitMarker`: reads and validates `stopped.json`; returns `None` on missing, unsafe, or malformed file.
pub fn read_quit_marker(env: &Env, platform: Platform, home: &str) -> Option<QuitMarker> {
    read_quit_marker_with(env, platform, home, None)
}

/// `read_quit_marker` with an optional expected owner UID for tests.
pub fn read_quit_marker_with(env: &Env, platform: Platform, home: &str, own_uid: Option<u32>) -> Option<QuitMarker> {
    let file = quit_marker_path(env, platform, home);
    let bytes = runtime_contents(&file, platform, own_uid).ok()?;
    valid_quit_marker(&js::parse_lossless(&String::from_utf8_lossy(&bytes)).ok()?)
}

/// `readServiceRuntime`: reads and validates `service.json`. Does not check that the process is alive.
pub fn read_service_runtime(env: &Env, platform: Platform, home: &str) -> Option<ServiceRuntime> {
    read_service_runtime_with(env, platform, home, None)
}

/// `read_service_runtime` with an optional expected owner UID for tests.
pub fn read_service_runtime_with(
    env: &Env,
    platform: Platform,
    home: &str,
    own_uid: Option<u32>,
) -> Option<ServiceRuntime> {
    let file = service_runtime_path(env, platform, home);
    let bytes = runtime_contents(&file, platform, own_uid).ok()?;
    valid_runtime(&js::parse_lossless(&String::from_utf8_lossy(&bytes)).ok()?)
}

/// `requestInstance`: sends one HTTP/1.1 request (`Connection: close`, no keep-alive) to the local engine and parses the JSON body.
pub async fn request_instance(
    runtime: &ServiceRuntime,
    route: &str,
    options: RequestOptions,
) -> Result<InstanceReply, InstanceError> {
    let payload: Option<Bytes> = options.body.map(|body| js::stringify_lossless(&body).into_bytes().into());
    let has_body = payload.is_some();
    let mut headers: Vec<(&'static str, String)> = options
        .headers
        .into_iter()
        .filter(|(name, _)| {
            let overridden = name.eq_ignore_ascii_case("host")
                || name.eq_ignore_ascii_case("origin")
                || name.eq_ignore_ascii_case("x-asb-source-token")
                || (has_body
                    && (name.eq_ignore_ascii_case("content-type") || name.eq_ignore_ascii_case("content-length")));
            !overridden
        })
        .collect();
    headers.push(("host", format!("127.0.0.1:{}", runtime.port)));
    headers.push(("origin", format!("http://127.0.0.1:{}", runtime.port)));
    headers.push(("X-ASB-Source-Token", runtime.source_token.clone()));
    if let Some(bytes) = &payload {
        headers.push(("content-type", "application/json".into()));
        headers.push(("content-length", bytes.len().to_string()));
    }
    let call = Call {
        method: options.method,
        path: route.to_owned(),
        headers,
        body: payload,
        limits: Limits { total: Some(options.timeout), ..Limits::default() },
    };
    let mut reply = send(&Target::loopback(runtime.port), call).await.map_err(connect_error)?;
    let bytes = reply.bytes(options.max_bytes).await.map_err(read_error)?;
    let body = js::parse_lossless(&String::from_utf8_lossy(&bytes)).map_err(|_| InstanceError::INVALID_JSON)?;
    Ok(InstanceReply { status_code: reply.status, body })
}

/// `findRunningService`: reads `service.json` and checks `GET /api/service` (`service === true`, matching `pid`).
pub async fn find_running_service(env: &Env, platform: Platform, home: &str) -> Option<ServiceRuntime> {
    find_running_service_with(env, platform, home, None).await
}

/// `find_running_service` with an optional expected owner UID for tests.
pub async fn find_running_service_with(
    env: &Env,
    platform: Platform,
    home: &str,
    own_uid: Option<u32>,
) -> Option<ServiceRuntime> {
    let runtime = read_service_runtime_with(env, platform, home, own_uid)?;
    service_answers(&runtime).await.then_some(runtime)
}

/// `api` (`scripts/asb-group.mjs` / `scripts/asb-connector.mjs`): one 15 s request returning the JSON body on HTTP 200 or the error message.
pub async fn api(
    runtime: &ServiceRuntime,
    route: &str,
    method: &'static str,
    body: Option<Lossless>,
) -> Result<Lossless, String> {
    let options = RequestOptions { method, body, timeout: Duration::from_secs(15), ..RequestOptions::default() };
    let reply = request_instance(runtime, route, options).await.map_err(|error| error.message.to_owned())?;
    if reply.status_code != 200 {
        let message = reply
            .body
            .get("error")
            .and_then(|item| match item {
                Lossless::String(units) => Some(units.to_string_lossy()),
                _ => None,
            })
            .unwrap_or_else(|| format!("ASB returned HTTP {}.", reply.status_code));
        return Err(message);
    }
    Ok(reply.body)
}

fn connect_error(error: ClientError) -> InstanceError {
    if error.code == "timeout" { InstanceError::TIMEOUT } else { InstanceError::CONNECT_FAILED }
}

fn read_error(error: ClientError) -> InstanceError {
    match error.code.as_str() {
        "timeout" => InstanceError::TIMEOUT,
        "too-large" => InstanceError::TOO_LARGE,
        // The end in the middle of a body, with no error of the socket.
        "ECONNRESET" if error.message == "aborted" => InstanceError::READ_FAILED,
        // Node.js gives an error of the socket and damaged HTTP to the request, also after the head.
        _ => InstanceError::CONNECT_FAILED,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}
