//! Wakes a closed Claude Desktop Code session on Linux: ASB starts the app's own pinned Claude Code program with no window
//! (`claude --resume <CLI session ID> -p` with stream-json input), so a native SendMessage can start a turn. The owner turns it on with the files
//! `wake.json` and `wake-key` of ASB.
//!
//! The key goes only into the environment of the process that ASB starts: never into an argument, a log line, an error, or a reply. So no type here
//! that has it has `Debug`.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use asb_core::claude::registry::{ClaudeRegistry, LiveRecord, RegistryIo};
use asb_core::data_cache::mtime_ms;
use asb_core::folder::{is_folder, read_dir_sorted};
use asb_core::js;
use asb_core::path::{self, SEP};
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::config_dir;
use asb_core::program::write_stderr;
use asb_core::references::is_uuid;
use asb_core::resume::{ResumeReply, program_args};
use asb_core::runtime_text::{SystemCall as _, read_text_of, uninterrupted};
use asb_core::safe_file::{mode, open_no_follow, owned};
use asb_core::text::{UNICODE_17, Utf8Decoder};
use regex::Regex;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::task::{AbortHandle, spawn_local};
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use url::Url;

use crate::tasks::{run_to_end, spawn_blocking};
use crate::usage::{Clock, LocalFuture, Timer};

pub const WAKES_PER_HOUR: usize = 60;
/// The cap over all sessions: each wake starts a model turn outside the app.
pub const WAKES_PER_HOUR_ALL: usize = 200;
/// What the reply of an open says about a process that ASB started.
pub const WAKE_NOTE: &str = "ASB started it with no window. It stops after 3 min of idle time.";

const HOUR_MS: i64 = 3_600_000;
const PERMISSION_MODES: [&str; 7] =
    ["default", "manual", "acceptEdits", "auto", "bypassPermissions", "dontAsk", "plan"];
const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "[::1]", "localhost"];
const MAX_FILE_BYTES: u64 = 4_096;
/// The end of a line with no end that ASB keeps, in UTF-16 units.
const MAX_LINE: usize = 1024 * 1024;
/// The time to end after its input closed.
const END_TIME: Duration = Duration::from_secs(60);

/// A wake file that ASB does not use, or cannot read.
#[derive(Debug)]
pub enum WakeConfigError {
    /// The user can repair it (`wake-config`): the text says what is wrong.
    Unsafe(String),
    Io(io::Error),
}

impl fmt::Display for WakeConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsafe(message) => formatter.write_str(message),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for WakeConfigError {}

fn config_error(message: impl Into<String>) -> WakeConfigError {
    WakeConfigError::Unsafe(message.into())
}

/// The text of one of ASB's own wake files: a regular file of this user (no symlink); the key with mode 0600, the config with no write for the group
/// or others. `None` when it does not exist.
fn read_own_file(folder: &str, name: &str, is_secret: bool) -> Result<Option<String>, WakeConfigError> {
    let handle = match uninterrupted(|| open_no_follow(path::join(&[folder, name]), Platform::Linux)) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(config_error(format!("ASB cannot read {name}: it must be a regular file, not a symlink.")));
        }
    };
    let info = uninterrupted(|| handle.metadata()).with_call("fstat").map_err(WakeConfigError::Io)?;
    if !info.is_file() || !owned(&info, Platform::Linux) {
        return Err(config_error(format!("{name} must be a regular file of this user.")));
    }
    if is_secret && mode(&info) & 0o177 != 0 {
        return Err(config_error("wake-key must be readable only by this user (mode 0600 or 0400)."));
    }
    if !is_secret && mode(&info) & 0o022 != 0 {
        return Err(config_error("wake.json must not be writable by the group or others."));
    }
    if info.len() > MAX_FILE_BYTES {
        return Err(config_error(format!("{name} is too large.")));
    }
    read_text_of(handle).map(Some).map_err(WakeConfigError::Io)
}

/// `wake.json`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WakeConfig {
    /// As the file has it.
    pub base_url: String,
    /// The Claude profile folder that ASB can wake sessions of, or `"*"` for any profile.
    pub config_dir: String,
}

impl WakeConfig {
    /// Whether this wake config covers the given Claude profile folder.
    pub fn matches(&self, profile_dir: &str) -> bool {
        self.config_dir == "*" || resolved(profile_dir) == self.config_dir
    }
}

/// The config in the ASB config folder; `None` when it does not exist.
pub fn read_wake_config(folder: &str) -> Result<Option<WakeConfig>, WakeConfigError> {
    let Some(text) = read_own_file(folder, "wake.json", false)? else { return Ok(None) };
    let value = js::parse(&text).map_err(|_| config_error("wake.json is not valid JSON."))?;
    let text_of = |key: &str| value.get(key).and_then(Value::as_str);
    let keys_ok = value
        .as_object()
        .is_some_and(|fields| fields.keys().all(|key| matches!(key.as_str(), "baseUrl" | "configDir")));
    let base_url = text_of("baseUrl").filter(|_| keys_ok);
    let config_dir = match value.get("configDir") {
        None => Some("*"),
        Some(Value::String(folder)) if folder == "*" || path::is_absolute(folder) => Some(folder.as_str()),
        _ => None,
    };
    let Some((base_url, config_dir)) = base_url.zip(config_dir) else {
        return Err(config_error(
            "wake.json needs \"baseUrl\" and an optional \"configDir\" (absolute path or \"*\").",
        ));
    };
    let Ok(url) = Url::parse(base_url) else {
        return Err(config_error("The baseUrl of wake.json is not a URL."));
    };
    let has_user = !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty());
    let is_loopback = || url.host_str().is_some_and(|host| LOOPBACK_HOSTS.contains(&host));
    // A token sent over plain HTTP must stay on this PC.
    let is_safe = match url.scheme() {
        _ if has_user => false,
        "https" => true,
        "http" => is_loopback(),
        _ => false,
    };
    if !is_safe {
        return Err(config_error(
            "The baseUrl of wake.json must use https, or http only to 127.0.0.1, ::1, or localhost.",
        ));
    }
    let config_dir = if config_dir == "*" { "*".to_owned() } else { resolved(config_dir) };
    Ok(Some(WakeConfig { base_url: base_url.to_owned(), config_dir }))
}

/// `path.resolve` of an absolute path.
fn resolved(folder: &str) -> String {
    path::resolve_here(folder).unwrap_or_else(|_| folder.to_owned())
}

/// The key. A caller puts no part of it in a message.
fn read_wake_key(folder: &str) -> Result<String, WakeConfigError> {
    // `\p{C}`: control, format, private, and unassigned characters.
    static HIDDEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"[\p{{C}}--[{UNICODE_17}]]")).expect("a constant pattern"));
    let text = read_own_file(folder, "wake-key", true)?.unwrap_or_default();
    let key = js::trim(&text);
    if key.is_empty() || key.contains(js::is_white_space) || HIDDEN.is_match(key) {
        return Err(config_error("wake-key is missing or is not one line of text."));
    }
    Ok(key.to_owned())
}

/// The numbers of a version like `2.1.10`; `None` for another name.
fn version_parts(name: &str) -> Option<Vec<f64>> {
    let number = |part: &str| {
        let is_number = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        is_number.then(|| js::parse_number(part))
    };
    name.split('.').map(number).collect()
}

/// The higher version first.
fn compare_versions(a: &[f64], b: &[f64]) -> std::cmp::Ordering {
    let part = |parts: &[f64], index: usize| parts.get(index).copied().unwrap_or(0.0);
    (0..a.len().max(b.len()))
        .map(|index| part(b, index).total_cmp(&part(a, index)))
        .find(|order| order.is_ne())
        .unwrap_or(std::cmp::Ordering::Equal)
}

/// The newest `<app folder>/claude-code/<version>/<hash>/claude` that resolves inside that folder and is an executable regular file of this user. No
/// other Claude program is used.
pub fn wake_binary(app_dir: &str) -> Option<String> {
    let real_path =
        |file: String| uninterrupted(|| fs::canonicalize(&file)).ok().map(|real| real.to_string_lossy().into_owned());
    let root = real_path(path::join(&[app_dir, "claude-code"]))?;
    let mut candidates = Vec::new();
    for version in read_dir_sorted(&root).unwrap_or_default() {
        let Some(parts) = version_parts(&version) else { continue };
        let folder = path::join(&[&root, &version]);
        for hash in read_dir_sorted(&folder).unwrap_or_default() {
            let Some(real) = real_path(path::join(&[&folder, &hash, "claude"])) else { continue };
            if !real.strip_prefix(&root).is_some_and(|rest| rest.starts_with(SEP)) {
                continue;
            }
            let Ok(info) = uninterrupted(|| fs::metadata(&real)) else { continue };
            if info.is_file() && owned(&info, Platform::Linux) && mode(&info) & 0o100 != 0 {
                candidates.push((parts.clone(), mtime_ms(&info), real));
            }
        }
    }
    candidates.sort_by(|a, b| compare_versions(&a.0, &b.0).then_with(|| b.1.total_cmp(&a.1)));
    candidates.into_iter().next().map(|(_, _, real)| real)
}

fn wake_binary_or_path(app_dir: &str, env: &Env, platform: Platform) -> Option<String> {
    wake_binary(app_dir).or_else(|| asb_core::platform_paths::find_executable("claude", platform, env).ok().flatten())
}

/// Only what Claude Code needs to run: no `CLAUDE_CODE_*` or `ANTHROPIC_*` value of the engine goes to the process.
fn child_env(env: &Env, home: &str, config_dir: &str, base_url: &str, key: String) -> Env {
    const KEPT: [&str; 7] = ["PATH", "HOME", "LANG", "USER", "LOGNAME", "SHELL", "TMPDIR"];
    let is_kept = |name: &str| name.starts_with("XDG_") || KEPT.contains(&name);
    let kept = env.iter().filter(|(name, _)| is_kept(name));
    let mut env: Env = kept.map(|(name, value)| (name.clone(), value.clone())).collect();
    // Claude reads `~/.claude.json` only without CLAUDE_CONFIG_DIR.
    if resolved(config_dir) != resolved(&path::join(&[home, ".claude"])) {
        env.insert("CLAUDE_CONFIG_DIR".to_owned(), config_dir.to_owned());
    }
    env.insert("ANTHROPIC_BASE_URL".to_owned(), base_url.to_owned());
    env.insert("ANTHROPIC_AUTH_TOKEN".to_owned(), key);
    env
}

/// What ASB starts. The environment has the key, so it has no `Debug`.
pub struct WakeCommand {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: Env,
}

/// A process that ASB started.
pub struct WakeProcess {
    pub pid: u32,
    /// The input. It closes when this goes away.
    pub input: Box<dyn Any>,
    pub output: Box<dyn AsyncRead + Unpin>,
    pub exit: LocalFuture<()>,
    /// Asks the process to end.
    pub signal: Box<dyn Fn()>,
}

/// Starts the process: `start_claude` outside tests.
pub type StartClaude = Box<dyn Fn(&WakeCommand) -> io::Result<WakeProcess>>;

/// `spawn` with `stdio: ['pipe', 'pipe', 'ignore']`. The process stays in the group of the engine.
#[cfg(unix)]
pub fn start_claude(claude: &WakeCommand) -> io::Result<WakeProcess> {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;

    use asb_core::process::start_with;
    use tokio::process::Command;

    // Not a normal pipe: the native input of a message looks at the kind of the stdin, and it must be a socket.
    let ((input, child_input), (output, child_output)) = (UnixStream::pair()?, UnixStream::pair()?);
    output.set_nonblocking(true)?;
    // The native input of a message writes to a copy of it: a session that does not read must not stop the engine.
    input.set_nonblocking(true)?;
    let output = tokio::net::UnixStream::from_std(output)?;
    let mut command = Command::new(&claude.program);
    command.args(&claude.args).current_dir(&claude.cwd).env_clear().envs(&claude.env);
    command.stdin(OwnedFd::from(child_input)).stdout(OwnedFd::from(child_output)).stderr(Stdio::null());
    let mut child = start_with(&mut command, Command::as_std_mut, Command::spawn)?;
    let pid = child.id().ok_or_else(|| io::Error::other("The process has no ID."))?;
    // `Hidden::end` asks for the signal only before the exit is known, so the ID is still the one of this process.
    let signal = Box::new(move || end_process(pid));
    let exit = Box::pin(async move { drop(child.wait().await) });
    Ok(WakeProcess { pid, input: Box::new(input), output: Box::new(output), exit, signal })
}

/// The wake runs only on Linux.
#[cfg(not(unix))]
pub fn start_claude(_claude: &WakeCommand) -> io::Result<WakeProcess> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(unix)]
fn end_process(pid: u32) {
    if let Some(pid) = rustix::process::Pid::from_raw(pid.cast_signed()) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
}

/// A local row of the Claude Desktop app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WakeSession {
    /// The ID of the session in the app.
    pub external_id: String,
    pub cwd: String,
    /// The CLI session IDs; the first one is current.
    pub cli_session_ids: Vec<String>,
    /// From the session record of the app; empty for none.
    pub permission_mode: String,
    pub model: String,
}

/// The folders of the source of the session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WakePlace {
    pub app_dir: String,
    /// The Claude profile folder.
    pub config_dir: String,
}

/// The settings of the wake. `new` has the values of the engine; tests change single members.
pub struct WakeOptions {
    pub platform: Platform,
    pub env: Env,
    pub home: String,
    /// The folder of `wake.json` and `wake-key`.
    pub folder: String,
    pub proc_dir: String,
    pub registry: Arc<ClaudeRegistry>,
    pub now: Clock,
    /// The process ends after this time with no message.
    pub idle: Duration,
    /// The process ends after a turn when no other message comes in this time.
    pub grace: Duration,
    pub poll: Duration,
    /// A turn with no progress in this time ends.
    pub stall: Duration,
    pub log: Box<dyn Fn(&str)>,
    pub start: StartClaude,
}

impl WakeOptions {
    pub fn new(env: &Env, home: &str, registry: Arc<ClaudeRegistry>) -> Self {
        let platform = Platform::CURRENT;
        Self {
            platform,
            env: env.clone(),
            home: home.to_owned(),
            folder: config_dir(env, platform, home),
            proc_dir: "/proc".to_owned(),
            registry,
            now: Arc::new(js::now_ms),
            idle: Duration::from_secs(180),
            grace: Duration::from_secs(180),
            poll: Duration::from_secs(1),
            stall: Duration::from_secs(15 * 60),
            log: Box::new(|line| write_stderr(&format!("ASB wake: {line}\n"))),
            start: Box::new(start_claude),
        }
    }
}

/// The processes of one session, in the registry of its profile.
#[derive(Clone)]
struct SessionIds {
    config_dir: String,
    /// In small letters.
    cli: HashSet<String>,
    host: String,
}

struct Inner {
    options: WakeOptions,
    /// By CLI session ID in small letters. A process that ends stays here until its exit.
    children: RefCell<HashMap<String, Rc<Hidden>>>,
    pending: RefCell<HashSet<String>>,
    starts: RefCell<HashMap<String, Vec<i64>>>,
    all_starts: RefCell<Vec<i64>>,
}

/// The wake of the engine. A clone is the same one. It needs a `LocalSet`.
#[derive(Clone)]
pub struct DesktopWake(Rc<Inner>);

/// Takes a session out of `pending` at the end of its start, also when the start panics.
struct Pending(DesktopWake, String);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.0.pending.borrow_mut().remove(&self.1);
    }
}

fn refused(message: impl Into<String>) -> ResumeReply {
    ResumeReply::Refused { message: message.into(), code: None }
}

fn refused_with(message: impl Into<String>, code: &'static str) -> ResumeReply {
    ResumeReply::Refused { message: message.into(), code: Some(code) }
}

/// `^[A-Za-z0-9][A-Za-z0-9._:[\]-]{0,127}$`
fn is_model(model: &str) -> bool {
    (1..=128).contains(&model.len())
        && model.starts_with(|char: char| char.is_ascii_alphanumeric())
        && model.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._:[]-".contains(&byte))
}

impl DesktopWake {
    pub fn new(options: WakeOptions) -> Self {
        Self(Rc::new(Inner {
            options,
            children: RefCell::default(),
            pending: RefCell::default(),
            starts: RefCell::default(),
            all_starts: RefCell::default(),
        }))
    }

    fn now(&self) -> i64 {
        (self.0.options.now)()
    }

    /// The config as it is now; `None` when the wake is off.
    pub async fn config(&self) -> Result<Option<WakeConfig>, WakeConfigError> {
        if self.0.options.platform != Platform::Linux {
            return Ok(None);
        }
        let folder = self.0.options.folder.clone();
        let read = spawn_blocking(move || read_wake_config(&folder)).await;
        read.unwrap_or_else(|error| Err(WakeConfigError::Io(io::Error::other(error))))
    }

    /// Starts a closed session. The start goes on when the caller goes away. An error is a start error that Node.js throws: the caller gives it to
    /// `OpenSlot::finish`.
    pub fn wake(
        &self,
        session: WakeSession,
        place: WakePlace,
        config: WakeConfig,
    ) -> LocalFuture<io::Result<ResumeReply>> {
        let reply = |reply: ResumeReply| -> LocalFuture<io::Result<ResumeReply>> { Box::pin(async { Ok(reply) }) };
        let first = session.cli_session_ids.first().filter(|id| is_uuid(id));
        let Some(key) = first.filter(|_| self.0.options.platform == Platform::Linux).map(|id| id.to_lowercase()) else {
            return reply(refused("ASB cannot wake this session."));
        };
        if !config.matches(&place.config_dir) {
            return reply(refused("The wake config is for another Claude profile."));
        }
        let child = self.0.children.borrow().get(&key).cloned();
        if let Some(child) = child {
            if child.is_stopping.get() {
                return reply(refused_with("It is stopping. Try again in a moment.", "busy"));
            }
            child.hold();
            return reply(ResumeReply::Live);
        }
        if !self.0.pending.borrow_mut().insert(key.clone()) {
            return reply(refused_with("ASB is already starting this session.", "busy"));
        }
        let pending = Pending(self.clone(), key);
        run_to_end(async move { pending.0.start(&pending.1, session, place, config).await })
    }

    /// The process that ASB started for this CLI session ID, while it still takes messages: not one that stops or ended.
    pub fn owned_process(&self, cli_session_id: &str) -> Option<u32> {
        self.running_child(cli_session_id).map(|child| child.pid)
    }

    fn running_child(&self, cli_session_id: &str) -> Option<Rc<Hidden>> {
        let children = self.0.children.borrow();
        children.get(&cli_session_id.to_lowercase()).filter(|child| !child.is_stopping.get()).cloned()
    }

    /// A hidden process runs or starts now: a stop of this engine would close its pipes in the middle of a turn.
    pub fn is_running(&self) -> bool {
        !self.0.children.borrow().is_empty() || !self.0.pending.borrow().is_empty()
    }

    /// A bind to the owned process (and a live answer of an open): its grace starts again and its idle time counts from now, so it cannot end between
    /// the bind and the delivery. False when ASB owns no such process.
    pub fn hold(&self, cli_session_id: &str) -> bool {
        let child = self.running_child(cli_session_id);
        if let Some(child) = &child {
            child.hold();
        }
        child.is_some()
    }

    /// For a stopping engine: closes the input of each hidden process.
    pub fn close(&self) {
        for child in self.0.children.borrow().values() {
            child.input.take();
        }
    }

    /// The live processes of the session in the registry of the profile (app or hidden).
    async fn session_records(&self, ids: &SessionIds) -> Vec<LiveRecord> {
        let (registry, folder) = (self.0.options.registry.clone(), path::join(&[&ids.config_dir, "sessions"]));
        let read = spawn_blocking(move || registry.read_live(&[&folder], false, &RegistryIo::system())).await;
        let mut records = read.ok().and_then(Result::ok).unwrap_or_default();
        records.retain(|record| {
            ids.cli.contains(&record.session_id.to_lowercase())
                || record.host_session_id.as_deref() == Some(ids.host.as_str())
        });
        records
    }

    /// A live process of the session in the registry, or any `claude` process with one of its IDs in its arguments.
    async fn has_process(&self, ids: &SessionIds) -> bool {
        if !self.session_records(ids).await.is_empty() {
            return true;
        }
        let proc_dir = self.0.options.proc_dir.clone();
        let read = spawn_blocking(move || program_args("claude", &proc_dir)).await;
        let programs = read.ok().and_then(Result::ok).unwrap_or_default();
        programs.iter().flatten().any(|arg| ids.cli.contains(&arg.to_lowercase()))
    }

    /// The reason of a limit, or `None`. Only a start that worked counts.
    fn limit_reply(&self, key: &str) -> Option<ResumeReply> {
        let now = self.now();
        let is_recent = |at_ms: &i64| now - at_ms < HOUR_MS;
        let mut starts = self.0.starts.borrow_mut();
        let own = starts.entry(key.to_owned()).or_default();
        own.retain(is_recent);
        if own.len() >= WAKES_PER_HOUR {
            let message = format!("ASB woke this session {WAKES_PER_HOUR} times in the last hour.");
            return Some(refused_with(message, "limit"));
        }
        let mut all = self.0.all_starts.borrow_mut();
        all.retain(is_recent);
        (all.len() >= WAKES_PER_HOUR_ALL).then(|| {
            let message = format!(
                "ASB woke {WAKES_PER_HOUR_ALL} sessions in the last hour. Open the session in the app, or try again later."
            );
            refused_with(message, "limit")
        })
    }

    async fn start(
        &self,
        key: &str,
        session: WakeSession,
        place: WakePlace,
        config: WakeConfig,
    ) -> io::Result<ResumeReply> {
        let options = &self.0.options;
        let ids = SessionIds {
            config_dir: place.config_dir.clone(),
            cli: session.cli_session_ids.iter().map(|id| id.to_lowercase()).collect(),
            host: session.external_id,
        };
        if self.has_process(&ids).await {
            return Ok(ResumeReply::Live);
        }
        if let Some(reply) = self.limit_reply(key) {
            return Ok(reply);
        }
        let permission_mode = if session.permission_mode.is_empty() { "default" } else { &*session.permission_mode };
        if !PERMISSION_MODES.contains(&permission_mode) {
            return Ok(refused("ASB does not know the permission mode of this session."));
        }
        if !is_model(&session.model) {
            return Ok(refused("ASB does not know the model of this session."));
        }
        let (cwd, app_dir, folder, env, platform) =
            (session.cwd.clone(), place.app_dir, options.folder.clone(), options.env.clone(), options.platform);
        let check = move || {
            if !path::is_absolute(&cwd) || !is_folder(&cwd) {
                return Err("The session folder is gone.".to_owned());
            }
            let binary = wake_binary_or_path(&app_dir, &env, platform)
                .ok_or_else(|| "ASB found no Claude Code binary to wake this session.".to_owned())?;
            read_wake_key(&folder).map(|key| (binary, key)).map_err(|error| error.to_string())
        };
        let (program, wake_key) = match spawn_blocking(check).await {
            Ok(Ok(found)) => found,
            Ok(Err(message)) => return Ok(refused(message)),
            Err(error) => return Ok(refused(error.to_string())),
        };
        let args = [
            "--resume",
            session.cli_session_ids.first().map_or("", String::as_str),
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-prompts",
            "none",
            "--permission-mode",
            permission_mode,
            "--model",
            &session.model,
        ];
        let command = WakeCommand {
            program,
            args: args.map(str::to_owned).into(),
            cwd: session.cwd,
            env: child_env(&options.env, &options.home, &place.config_dir, &config.base_url, wake_key),
        };
        let process = match (options.start)(&command) {
            Ok(started) => started,
            Err(error) => {
                self.log(key, &format!("did not start: {error}"));
                return Ok(refused("ASB could not start Claude Code."));
            }
        };
        drop(command);
        let pid = process.pid;
        let now = self.now();
        self.0.starts.borrow_mut().entry(key.to_owned()).or_default().push(now);
        self.0.all_starts.borrow_mut().push(now);
        Hidden::watch(self, key, ids, process);
        self.log(key, &format!("started, PID {pid}"));
        Ok(ResumeReply::Opened)
    }

    fn log(&self, key: &str, text: &str) {
        (self.0.options.log)(&format!("session {} {text}.", &key[..8]));
    }
}

/// A process with no window that ASB started, and the rules of its life: it ends at the first turn result when no other message comes in the grace,
/// after the idle time with no message, and as soon as its turn ends when another process of the session appears. It ends when its input closes.
struct Hidden {
    wake: DesktopWake,
    key: String,
    ids: SessionIds,
    pid: u32,
    input: Cell<Option<Box<dyn Any>>>,
    signal: Box<dyn Fn()>,
    started_at_ms: i64,
    /// Zero for not yet.
    ready_at_ms: Cell<i64>,
    last_event_at_ms: Cell<i64>,
    last_result_at_ms: Cell<i64>,
    held_at_ms: Cell<i64>,
    is_in_turn: Cell<bool>,
    saw_turn: Cell<bool>,
    ends_at_turn_end: Cell<bool>,
    /// ASB closed its input, or it ended.
    is_ended: Cell<bool>,
    /// ASB closed its input, but it still runs: a message sent to it now would be lost.
    is_stopping: Cell<bool>,
    grace: RefCell<Option<Timer>>,
    /// The time to end after its input closed.
    end_timer: RefCell<Option<Timer>>,
    poll: RefCell<Option<AbortHandle>>,
}

impl Hidden {
    fn watch(wake: &DesktopWake, key: &str, ids: SessionIds, process: WakeProcess) {
        let now = wake.now();
        let WakeProcess { pid, input, output, exit, signal } = process;
        let child = Rc::new(Self {
            wake: wake.clone(),
            key: key.to_owned(),
            ids,
            pid,
            input: Cell::new(Some(input)),
            signal,
            started_at_ms: now,
            ready_at_ms: Cell::new(0),
            last_event_at_ms: Cell::new(now),
            last_result_at_ms: Cell::new(0),
            held_at_ms: Cell::new(0),
            is_in_turn: Cell::new(false),
            saw_turn: Cell::new(false),
            ends_at_turn_end: Cell::new(false),
            is_ended: Cell::new(false),
            is_stopping: Cell::new(false),
            grace: RefCell::default(),
            end_timer: RefCell::default(),
            poll: RefCell::default(),
        });
        wake.0.children.borrow_mut().insert(key.to_owned(), child.clone());
        spawn_local(child.clone().read_events(output));
        let (polled, period) = (child.clone(), wake.0.options.poll);
        let poll = spawn_local(async move {
            let mut ticks = interval_at(Instant::now() + period, period);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                // A slow round does not hold the next one, as with `setInterval`.
                spawn_local(polled.clone().check());
            }
        });
        *child.poll.borrow_mut() = Some(poll.abort_handle());
        // Its end is seen also when nobody waits for it, so it does not stay as a zombie.
        spawn_local(async move {
            exit.await;
            child.exited();
        });
    }

    fn now(&self) -> i64 {
        self.wake.now()
    }

    fn start_grace(self: &Rc<Self>) {
        let child = self.clone();
        let timer = Timer::new(self.wake.0.options.grace, move || {
            child.grace.take();
            child.end("the turn ended");
        });
        self.grace.replace(Some(timer));
    }

    fn end(self: &Rc<Self>, reason: &str) {
        if self.is_ended.replace(true) {
            return;
        }
        self.is_stopping.set(true);
        self.grace.take();
        self.wake.log(&self.key, &format!("ends: {reason}"));
        self.input.take();
        let child = self.clone();
        self.end_timer.replace(Some(Timer::new(END_TIME, move || (child.signal)())));
    }

    fn hold(self: &Rc<Self>) {
        if self.is_ended.get() {
            return;
        }
        self.held_at_ms.set(self.now());
        let has_grace = self.grace.borrow().is_some();
        if has_grace {
            self.start_grace();
        }
    }

    fn exited(&self) {
        self.is_ended.set(true);
        if let Some(poll) = self.poll.take() {
            poll.abort();
        }
        self.grace.take();
        self.end_timer.take();
        self.wake.0.children.borrow_mut().remove(&self.key);
    }

    async fn read_events(self: Rc<Self>, mut output: Box<dyn AsyncRead + Unpin>) {
        let (mut decoder, mut buffered, mut bytes) = (Utf8Decoder::default(), String::new(), vec![0; 64 * 1024]);
        while let Ok(count @ 1..) = output.read(&mut bytes).await {
            buffered.push_str(&decoder.push(&bytes[..count]));
            if let Some(end) = buffered.rfind('\n') {
                let rest = buffered.split_off(end + 1);
                for line in std::mem::replace(&mut buffered, rest)[..end].split('\n') {
                    self.on_line(line);
                }
            }
            // A text has at least as many bytes as units.
            if buffered.len() > MAX_LINE {
                buffered = js::utf16_slice(&buffered, -(MAX_LINE as isize), None).into_owned();
            }
        }
    }

    fn on_line(self: &Rc<Self>, line: &str) {
        let Ok(event) = js::parse(line) else { return };
        self.last_event_at_ms.set(self.now());
        match event.get("type").and_then(Value::as_str) {
            // ASB answers no host request (an auth refresh, a permission prompt): it ends the process.
            Some("control_request") => self.end("Claude asked the host for an answer"),
            Some("result") => {
                self.is_in_turn.set(false);
                self.last_result_at_ms.set(self.now());
                if self.ends_at_turn_end.get() {
                    self.end("another process has the session");
                } else {
                    self.start_grace();
                }
            }
            Some("assistant" | "user" | "stream_event") => {
                self.is_in_turn.set(true);
                self.saw_turn.set(true);
                self.grace.take();
            }
            _ => {}
        }
    }

    async fn check(self: Rc<Self>) {
        if self.is_ended.get() {
            return;
        }
        let records = self.wake.session_records(&self.ids).await;
        if self.is_ended.get() {
            return;
        }
        let own = records.iter().find(|record| record.pid == self.pid);
        if self.ready_at_ms.get() == 0 && own.is_some_and(|own| own.messaging_socket_path.is_some()) {
            self.ready_at_ms.set(self.now());
        }
        // A message can take a while to give its first stdout event; the registry shows the turn at once.
        let is_busy = |own: &LiveRecord| {
            own.status.as_deref() == Some("busy") && own.status_updated_at > self.last_result_at_ms.get() as f64
        };
        if own.is_some_and(is_busy) {
            if !self.is_in_turn.get() {
                self.last_event_at_ms.set(self.now());
            }
            self.is_in_turn.set(true);
            self.saw_turn.set(true);
            self.grace.take();
        }
        let options = &self.wake.0.options;
        let is_over = |since_ms: i64, limit: Duration| self.now() - since_ms >= limit.as_millis() as i64;
        let ready_at_ms = self.ready_at_ms.get();
        let quiet_since_ms = if ready_at_ms == 0 { self.started_at_ms } else { ready_at_ms }.max(self.held_at_ms.get());
        if records.iter().any(|record| record.pid != self.pid) {
            self.ends_at_turn_end.set(true);
            if !self.is_in_turn.get() {
                self.end("another process has the session");
            }
        } else if !self.saw_turn.get() && is_over(quiet_since_ms, options.idle) {
            self.end(if ready_at_ms == 0 { "it did not start" } else { "no message came" });
        } else if self.is_in_turn.get() && is_over(self.last_event_at_ms.get(), options.stall) {
            self.end("its turn showed no progress");
        }
    }
}
