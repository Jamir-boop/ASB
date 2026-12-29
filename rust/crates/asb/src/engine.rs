//! `asb engine`: the run, the start, and the stop of the ASB engine (port of `scripts/asb-engine.mjs`; `engine_windows` has its Windows parts).

use std::cell::{Cell, RefCell};
use std::fs::{self, File, OpenOptions};
use std::future::pending;
use std::io;
use std::process::Stdio;
use std::rc::Rc;
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::linux_system::{BoardProbe, MSYS2_FOLDER, VERSION, board_check, library_folders, package_program};
use asb_core::machine_group::AsbVersion;
use asb_core::memory_trim::{MALLOC_ENV, forget_malloc_env};
use asb_core::path::{self, posix};
use asb_core::platform::{Env, Platform, env_text};
use asb_core::platform_paths::{cache_dir, config_dir, runtime_dir, state_dir};
use asb_core::process::{
    RunError, RunOptions, RunOutput, Runner, ignored_output, pid_error, random_hex, run_command, start_with,
};
use asb_core::program;
use asb_core::resume::detach;
use asb_core::runtime_text::{SystemCall as _, read_text, spawn_message};
use asb_core::safe_file::create_private_dir_sync;
use asb_engine::instance::{
    PreparedRuntime, RequestOptions, RuntimeHooks, ServiceRuntime, find_running_service, prepare_instance_runtime,
    protect_windows_folder, publish_instance_runtime, quit_marker_path, remove_instance_runtime, request_instance,
    write_quit_marker,
};
use asb_engine::sounds::{SoundPlayer, SoundPlayerOptions, start_player};
use asb_engine::wiring::{Engine, EngineOptions};
use tokio::process::Command;
use tokio::sync::{Mutex, OnceCell};
use tokio::task::{spawn_blocking, spawn_local};
use tokio::time::{Instant, sleep};

use crate::service::{BoxFuture, should_start_tray};
use crate::signals::StopSignals;

const USAGE: &str = "Usage: asb engine run|start|stop|status";
const STOP_LIMIT: Duration = Duration::from_secs(5);
const START_LIMIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(200);

/// The build of a package: the commit and its time. A checkout or an old install can have no build.
pub fn read_asb_build(file: &str) -> (String, i64) {
    let read = || {
        let text = read_text(file).ok()?;
        let (commit, seconds) = text.strip_suffix('\n').unwrap_or(&text).split_once(' ')?;
        let is_commit = commit.len() == 40 && commit.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        let is_time = (1..=12).contains(&seconds.len()) && seconds.bytes().all(|byte| byte.is_ascii_digit());
        (is_commit && is_time).then(|| Some((commit.to_owned(), seconds.parse::<i64>().ok()? * 1000)))?
    };
    read().unwrap_or_default()
}

/// `switchboardPort(env.PORT)`: an empty value is no port.
pub fn switchboard_port(env: &Env) -> io::Result<u16> {
    let port = js::parse_number(env.get("PORT").map_or("4629", String::as_str));
    if port.fract() != 0.0 || !(1.0..=65535.0).contains(&port) {
        return Err(io::Error::other("PORT must be an integer from 1 to 65535."));
    }
    Ok(port as u16)
}

/// The launcher that the tray opens the board with.
pub fn tray_launcher(env: &Env, root: &str) -> String {
    let installed = env_text(env, "ASB_INSTALLED_LAUNCHER");
    if posix::is_absolute(installed) { installed.to_owned() } else { posix::join(&[root, "scripts", "asb"]) }
}

pub fn engine_log_path(env: &Env, platform: Platform, home: &str) -> String {
    path::join(&[&state_dir(env, platform, home), "engine.log"])
}

/// Each engine start keeps the log of the engine before it.
pub(crate) fn keep_previous_log(log: &str) {
    let _ = fs::rename(log, format!("{log}.1"));
}

/// The folders that the Windows engine limits to the user with icacls.
pub fn engine_folders(env: &Env, platform: Platform, home: &str) -> [String; 4] {
    [
        config_dir(env, platform, home),
        state_dir(env, platform, home),
        runtime_dir(env, platform, home),
        cache_dir(env, platform, home),
    ]
}

/// What `run_engine` gets from its caller.
pub struct EngineRun {
    /// The environment of the engine. A caller with the one of this process calls `memory_trim::forget_process_malloc_env` before.
    pub env: Env,
    pub home: String,
    pub platform: Platform,
    /// The folder of the ASB package.
    pub root: String,
    /// Removes the runtime record at the end; tests replace it.
    pub remove_record: RemoveRecord,
}

/// The file, its record, and the platform.
pub type RemoveRecord = fn(&str, &ServiceRuntime, Platform) -> io::Result<()>;

impl EngineRun {
    pub fn new(env: &Env, home: &str, platform: Platform, root: &str) -> Self {
        let remove_record: RemoveRecord =
            |file, own, platform| remove_instance_runtime(file, own.pid, &own.source_token, platform, None);
        Self { env: env.clone(), home: home.into(), platform, root: root.into(), remove_record }
    }
}

/// The steps of a stop in their order, each with what it closes: an engine that does not end names what is still open.
const STOP_STEPS: [(&str, &str); 8] = [
    ("usage ledger save", "usage ledger"),
    ("reader positions save", "reader positions"),
    ("tray stop", "tray"),
    ("manifest removal", "runtime file"),
    ("relay stop", "message relay"),
    ("machine links stop", "machine links"),
    ("phone access stop", "phone access"),
    ("server close", "server"),
];

/// Own names (C-01 point 1): Node.js names its handles here.
fn open_resources(step: &str) -> String {
    let done = STOP_STEPS.iter().position(|(name, _)| *name == step);
    let open = match step {
        "none" => &[],
        _ => &STOP_STEPS[done.unwrap_or(0)..],
    };
    let names: Vec<_> = open.iter().map(|(_, resource)| *resource).collect();
    if names.is_empty() { "none".into() } else { names.join(", ") }
}

/// An engine that runs in this process.
struct Running {
    env: Env,
    platform: Platform,
    root: String,
    prepared: PreparedRuntime,
    marker_file: String,
    remove_record: RemoveRecord,
    port: u16,
    source_token: String,
    engine: OnceCell<Engine>,
    /// The start holds it: a stop waits for its end.
    startup: Mutex<()>,
    /// `Engine::start` ended, and the rest of the start goes on.
    has_started: Cell<bool>,
    is_stopping: Cell<bool>,
    is_shutting_down: Cell<bool>,
    /// The start failed: a signal that comes before the end of the process keeps exit code 1.
    has_failed: Cell<bool>,
    is_quit_requested: Cell<bool>,
    is_removing_record: Cell<bool>,
    record: RefCell<Option<ServiceRuntime>>,
    /// The PID while the tray runs.
    tray: Cell<Option<u32>>,
    /// One cleanup, also for two callers.
    cleanup: OnceCell<Result<(), String>>,
}

/// Runs the engine until it stops. It comes back only with the error of a start that failed: a clean stop ends the process.
///
/// The calling thread must live as long as the process: Linux ends the tray with the thread that started it.
pub async fn run_engine(options: EngineRun) -> io::Result<()> {
    let EngineRun { mut env, home, platform, root, remove_record } = options;
    // The ASB glibc settings of the start belong to this process: the relay, the tray, and the apps that ASB opens get only the values of the user.
    forget_malloc_env(&mut env);
    if platform.is_windows() {
        for folder in engine_folders(&env, platform, &home) {
            create_private_dir_sync(&folder)?;
            protect_windows_folder(&folder, &env, &run_command, program::log_error);
        }
    }
    let answers = None::<fn(ServiceRuntime) -> std::future::Ready<bool>>;
    let prepared = prepare_instance_runtime(&env, platform, &home, answers, &RuntimeHooks::default()).await?;
    let port = switchboard_port(&env)?;
    let (build, build_at_ms) = read_asb_build(&path::join(&[&root, "src", "build.txt"]));
    let running = Rc::new(Running {
        marker_file: quit_marker_path(&env, platform, &home),
        remove_record,
        platform,
        root: root.clone(),
        prepared,
        port,
        source_token: random_hex(32),
        engine: OnceCell::new(),
        startup: Mutex::default(),
        has_started: Cell::default(),
        is_stopping: Cell::default(),
        is_shutting_down: Cell::default(),
        has_failed: Cell::default(),
        is_quit_requested: Cell::default(),
        is_removing_record: Cell::default(),
        record: RefCell::default(),
        tray: Cell::default(),
        cleanup: OnceCell::new(),
        env: env.clone(),
    });
    let own_program = program::own_program()?.to_string_lossy().into_owned();
    let sound_env = env.clone();
    let player = SoundPlayer::new(SoundPlayerOptions {
        platform,
        folder: format!("{}{}", path::join(&[&root, "assets", "sounds"]), path::SEP),
        start: Box::new(move |program, args, has_input| start_player(program, args, has_input, &sound_env)),
        log: Box::new(program::log_error),
    });
    let on_stop = Rc::downgrade(&running);
    let version = AsbVersion { version: VERSION.into(), build, build_at_ms };
    let options = EngineOptions {
        platform,
        source_token: running.source_token.clone(),
        bridge_command: vec![own_program, "bridge".into()],
        play_sound: Some(Rc::new(move |sound| player.play(sound))),
        on_stop: Rc::new(move || {
            if let Some(running) = on_stop.upgrade() {
                running.quit();
            }
        }),
        ..EngineOptions::new(&env, &home, port, &root, version)
    };
    let _ = running.engine.set(Engine::new(options)?);

    let mut signals = StopSignals::new()?;
    let stopped = running.clone();
    spawn_local(async move {
        loop {
            stopped.shutdown(signals.next().await);
        }
    });
    let result = running.start().await;
    if let Err(error) = result {
        // A cleanup that fails gives its own error, and a stop that began before ends the process.
        let stopped = running.stop().await;
        if !running.is_shutting_down.get() {
            running.has_failed.set(true);
            return Err(stopped.err().map_or(error, io::Error::other));
        }
    }
    pending().await
}

impl Running {
    fn engine(&self) -> &Engine {
        self.engine.get().expect("the engine is made before the start")
    }

    /// The order of the start: identity, positions, listen, phone access, machine group, usage ledger, and relay (`Engine::start`), then the runtime
    /// record, the tray, the line on stdout, and ASB Bridge.
    async fn start(self: &Rc<Self>) -> io::Result<()> {
        let _startup = self.startup.lock().await;
        self.engine().start().await?;
        if self.is_stopping.get() {
            return Ok(());
        }
        self.has_started.set(true);
        let (prepared, record) = (self.prepared.clone(), self.own_record());
        spawn_blocking(move || publish_instance_runtime(&prepared, &record, None)).await??;
        self.record.replace(Some(self.own_record()));
        if !self.is_stopping.get() && should_start_tray(&self.env, self.platform) {
            self.start_tray().await?;
        }
        if !self.is_stopping.get() {
            program::log(&format!("ASB service: http://127.0.0.1:{}", self.port));
        }
        self.engine().finish_update();
        Ok(())
    }

    fn own_record(&self) -> ServiceRuntime {
        ServiceRuntime { pid: std::process::id(), port: self.port, source_token: self.source_token.clone() }
    }

    /// The tray needs only GLib. Without the board, the tray has no Open ASB (ASB_BOARD=0).
    async fn start_tray(self: &Rc<Self>) -> io::Result<()> {
        let tray = package_program(&self.root, "asb-tray", self.platform);
        let (env, program) = (self.env.clone(), tray.clone());
        let folders = library_folders(&env, self.platform, MSYS2_FOLDER)?;
        let check =
            move || board_check(BoardProbe { env: &env, run: &run_command, program: &program, folders: &folders });
        let board = spawn_blocking(check).await?;
        if board.versions.glib.is_none() {
            program::log_error("ASB cannot start its tray icon: GLib was not found.");
            return Ok(());
        }
        if self.is_stopping.get() {
            return Ok(());
        }
        let mut env = self.env.clone();
        env.shift_remove("ASB_BOARD");
        if !board.ok {
            env.insert("ASB_BOARD".into(), "0".into());
        }
        env.insert("ASB_ENGINE_PID".into(), std::process::id().to_string());
        env.insert("ASB_ENGINE_URL".into(), format!("http://127.0.0.1:{}", self.port));
        env.insert("ASB_SOURCE_TOKEN".into(), self.source_token.clone());
        env.insert("ASB_LAUNCHER".into(), tray_launcher(&self.env, &self.root));
        let started = ignored_output().and_then(|output| {
            let mut command = Command::new(&tray);
            command.env_clear().envs(&env).stdin(Stdio::null()).stdout(output).stderr(Stdio::inherit());
            start_with(&mut command, Command::as_std_mut, Command::spawn)
        });
        let mut child = match started {
            Ok(child) => child,
            Err(error) => {
                // An event in Node.js: this line comes after the one of the service.
                spawn_local(async move {
                    program::log_error(&format!("ASB cannot start its tray icon: {}", spawn_message(&error, &tray)));
                });
                return Ok(());
            }
        };
        self.tray.set(child.id());
        let running = self.clone();
        spawn_local(async move {
            let code = child.wait().await.ok().and_then(|status| status.code());
            running.tray.set(None);
            if !running.is_stopping.get() && code != Some(0) {
                let code = code.map_or_else(|| "null".into(), |code| code.to_string());
                program::log_error(&format!("ASB tray icon stopped with exit code {code}."));
            }
        });
        Ok(())
    }

    /// The stop route of the server.
    fn quit(self: &Rc<Self>) {
        if self.is_stopping.get() || self.is_quit_requested.replace(true) {
            return;
        }
        let (running, file, token) = (self.clone(), self.marker_file.clone(), self.source_token.clone());
        spawn_local(async move {
            let written = spawn_blocking(move || write_quit_marker(&file, &token)).await;
            if let Err(error) = written.map_err(io::Error::other).and_then(|result| result) {
                program::log_error(&format!("Cannot write ASB quit marker: {error}"));
            }
            running.shutdown("the stop request");
        });
    }

    /// A cleanup step that never ends must not keep the engine until systemd kills it; a clean stop exits at once.
    fn shutdown(self: &Rc<Self>, reason: &'static str) {
        self.is_shutting_down.set(true);
        self.is_stopping.set(true);
        let running = self.clone();
        spawn_local(async move {
            sleep(STOP_LIMIT).await;
            let step = running.stop_step();
            program::log_error(&format!(
                "ASB engine is still running 5 s after {reason}. Pending cleanup step: {step}. Open resources: {}.",
                open_resources(step)
            ));
            program::exit(1);
        });
        // An open request (a machine-group peer that is offline) must not keep the event loop after the cleanup.
        // shortcut: the exit does not wait for a save of Pending state, the palette, the app sources, or the usage message and rate caches that is
        // still open (a change made just before the stop can be lost, a .tmp file can stay); await those writes here if a lost change is reported.
        let running = self.clone();
        spawn_local(async move {
            match running.stop().await {
                Ok(()) => program::exit(i32::from(running.has_failed.get())),
                Err(message) => {
                    program::log_error(&format!("Cannot stop ASB service: {message}"));
                    program::exit(1);
                }
            }
        });
    }

    fn stop_step(&self) -> &'static str {
        if self.is_removing_record.get() { "manifest removal" } else { self.engine().stop_step() }
    }

    async fn stop(&self) -> Result<(), String> {
        self.is_stopping.set(true);
        self.cleanup.get_or_init(|| self.clean_up()).await.clone()
    }

    async fn clean_up(&self) -> Result<(), String> {
        // `Engine::stop` waits for `Engine::start` by itself, and ends it early.
        if self.has_started.get() {
            drop(self.startup.lock().await);
        }
        let removed = RefCell::new(Ok(()));
        let stopped = self
            .engine()
            .stop(async {
                #[cfg(unix)]
                if let Some(tray) = self.tray.get().and_then(|pid| rustix::process::Pid::from_raw(pid as i32)) {
                    let _ = rustix::process::kill_process(tray, rustix::process::Signal::TERM);
                }
                self.is_removing_record.set(true);
                let result = self.remove_record().await;
                *removed.borrow_mut() = result;
                self.is_removing_record.set(false);
            })
            .await;
        stopped.and(removed.into_inner()).map_err(|error| error.to_string())
    }

    async fn remove_record(&self) -> io::Result<()> {
        let Some(record) = self.record.borrow_mut().take() else { return Ok(()) };
        let (file, platform, remove) = (self.prepared.file.clone(), self.platform, self.remove_record);
        spawn_blocking(move || remove(&file, &record, platform)).await?
    }
}

pub type FindFn<'a> = &'a dyn Fn() -> BoxFuture<'a, Option<ServiceRuntime>>;
/// `systemctl` with these arguments. The window launcher does more at the same time, so this is async.
pub type SystemctlFn<'a> = &'a dyn Fn(&'static [&'static str]) -> BoxFuture<'a, Result<RunOutput, RunError>>;
/// Starts a detached program that goes on after this one. Its errors do not count: the caller waits for the engine.
pub type StartProgramFn<'a> = &'a dyn Fn(Detached<'_>) -> io::Result<()>;

/// A program that goes on after its caller.
pub struct Detached<'a> {
    pub program: &'a str,
    pub args: &'a [&'a str],
    pub env: &'a Env,
    /// The file of its output; `None` for no output.
    pub log: Option<File>,
}

pub fn start_detached(start: Detached<'_>) -> io::Result<()> {
    let mut command = Command::new(start.program);
    command.args(start.args).env_clear().envs(start.env).stdin(Stdio::null());
    match start.log {
        Some(log) => command.stdout(log.try_clone()?).stderr(log),
        None => command.stdout(ignored_output()?).stderr(ignored_output()?),
    };
    detach(command.as_std_mut());
    start_with(&mut command, Command::as_std_mut, Command::spawn).map(drop)
}

pub fn system_systemctl<'a>(args: &'static [&'static str]) -> BoxFuture<'a, Result<RunOutput, RunError>> {
    Box::pin(async move {
        let run = spawn_blocking(move || run_command("systemctl", args, &RunOptions::default()));
        run.await.unwrap_or_else(|error| Err(RunError { message: error.to_string(), ..RunError::default() }))
    })
}

/// What the start, the status, and the stop of the engine use.
#[derive(Clone, Copy)]
pub struct EngineTools<'a> {
    pub env: &'a Env,
    pub home: &'a str,
    /// The `asb` program of the engine.
    pub program: &'a str,
    pub systemctl: SystemctlFn<'a>,
    pub find: FindFn<'a>,
    pub start_program: StartProgramFn<'a>,
    pub log: &'a dyn Fn(&str),
    pub log_error: &'a dyn Fn(&str),
    pub start_limit: Duration,
    pub poll: Duration,
}

impl<'a> EngineTools<'a> {
    pub fn new(env: &'a Env, home: &'a str, program: &'a str, find: FindFn<'a>) -> Self {
        Self {
            env,
            home,
            program,
            systemctl: &system_systemctl,
            find,
            start_program: &start_detached,
            log: &program::log,
            log_error: &program::log_error,
            start_limit: START_LIMIT,
            poll: POLL,
        }
    }

    async fn systemctl(&self, args: &'static [&'static str]) -> Option<String> {
        (self.systemctl)(args).await.ok().map(|output| js::trim(&output.stdout).to_owned())
    }

    /// Asks for the engine after each wait until the time limit.
    pub(crate) async fn wait_for_engine(&self) -> Option<ServiceRuntime> {
        let deadline = Instant::now() + self.start_limit;
        while Instant::now() < deadline {
            sleep(self.poll).await;
            if let Some(runtime) = (self.find)().await {
                return Some(runtime);
            }
        }
        None
    }
}

/// Gives the engine that runs, or starts one: the user service when it is enabled, else a detached process.
pub async fn start_engine(tools: &EngineTools<'_>) -> io::Result<ServiceRuntime> {
    const JOURNAL: &str = "journalctl --user -u asb.service";
    if let Some(running) = (tools.find)().await {
        return Ok(running);
    }
    let is_enabled = tools.systemctl(&["--user", "is-enabled", "asb.service"]).await.as_deref() == Some("enabled");
    let mut is_skipped = false;
    if is_enabled {
        if tools.systemctl(&["--user", "start", "asb.service"]).await.is_none() {
            return Err(io::Error::other(format!("ASB cannot start its engine. See {JOURNAL}.")));
        }
        const CONDITION: &[&str] = &["--user", "show", "--property=ConditionResult", "--value", "asb.service"];
        is_skipped = tools.systemctl(CONDITION).await.as_deref() == Some("no");
        if is_skipped {
            (tools.log_error)(
                "The ASB user service starts a launcher that is gone, so ASB starts its engine without it. Run asb service install to repair the service.",
            );
        }
    }
    let mut place = JOURNAL.to_owned();
    if !is_enabled || is_skipped {
        place = engine_log_path(tools.env, Platform::Linux, tools.home);
        create_private_dir_sync(path::dirname(&place))?;
        keep_previous_log(&place);
        let log = open_log(&place, 0o600)?;
        let set_by_user = |(name, _): &(&str, &str)| !tools.env.contains_key(*name);
        let own = MALLOC_ENV.into_iter().filter(set_by_user).map(|(name, value)| (name.to_owned(), value.to_owned()));
        let env = own.chain(tools.env.clone()).collect();
        let _ = (tools.start_program)(Detached {
            program: tools.program,
            args: &["engine", "run"],
            env: &env,
            log: Some(log),
        });
    }
    match tools.wait_for_engine().await {
        Some(runtime) => Ok(runtime),
        None => Err(io::Error::other(format!("ASB cannot start its engine. See {place}."))),
    }
}

/// `openSync(file, 'w', mode)`
pub(crate) fn open_log(file: &str, mode: u32) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    #[cfg(not(unix))]
    let _ = mode;
    options.open(file).with_path("open", file)
}

/// Stops this engine and waits for its end. A service handoff (`follow`) uses the same clean shutdown as systemd, without an explicit quit marker.
pub async fn stop_running(runtime: Option<ServiceRuntime>, log: &dyn Fn(&str), follow: bool) -> io::Result<i32> {
    let Some(runtime) = runtime else {
        log("ASB engine is not running.");
        return Ok(0);
    };
    if follow {
        end_process(runtime.pid)?;
    } else {
        let options =
            RequestOptions { method: "POST", body: Some(Lossless::Object(Default::default())), ..Default::default() };
        let reply = request_instance(&runtime, "/api/engine/stop", options).await.map_err(io::Error::other)?;
        if reply.status_code != 200 {
            let error = reply.body.get("error").map(Lossless::to_value).filter(js::truthy);
            return Err(io::Error::other(error.map_or_else(
                || format!("The ASB engine refused the stop (HTTP {}).", reply.status_code),
                |error| js::string_of(&error).into_owned(),
            )));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match pid_error(runtime.pid).as_deref() {
            None => sleep(Duration::from_millis(100)).await,
            Some("ESRCH") => {
                log("ASB engine stopped.");
                return Ok(0);
            }
            Some(code) => return Err(io::Error::other(format!("kill {code}"))),
        }
    }
    Err(io::Error::other("The ASB engine did not stop in 10 s."))
}

/// `process.kill(pid, 'SIGTERM')`
#[cfg(unix)]
fn end_process(pid: u32) -> io::Result<()> {
    use asb_core::process::error_code;
    use rustix::process::{Pid, Signal, kill_process};
    let pid = Pid::from_raw(pid as i32).ok_or_else(|| io::Error::other("kill ESRCH"))?;
    kill_process(pid, Signal::TERM).map_err(|error| io::Error::other(format!("kill {}", error_code(&error.into()))))
}

/// Only the Linux user service hands an engine over.
#[cfg(not(unix))]
fn end_process(_pid: u32) -> io::Result<()> {
    Err(io::Error::other("kill ENOSYS"))
}

/// `asb engine run` of this package, for `ServiceOptions`.
pub fn run_of_service<'a>(env: &'a Env, home: &'a str, platform: Platform) -> BoxFuture<'a, io::Result<()>> {
    Box::pin(async move {
        let root = program::package_root()?.to_string_lossy();
        run_engine(EngineRun::new(env, home, platform, &root)).await
    })
}

/// `start_engine` for `ServiceOptions`, with its runner.
pub fn start_of_service<'a>(env: &'a Env, home: &'a str, run: Runner<'a>) -> BoxFuture<'a, io::Result<ServiceRuntime>> {
    Box::pin(async move {
        let program = program::own_program()?.to_string_lossy();
        let systemctl = |args: &'static [&'static str]| -> BoxFuture<'_, _> {
            Box::pin(async move { run("systemctl", args, &RunOptions::default()) })
        };
        let find = || -> BoxFuture<'_, _> { Box::pin(find_running_service(env, Platform::Linux, home)) };
        start_engine(&EngineTools { systemctl: &systemctl, ..EngineTools::new(env, home, &program, &find) }).await
    })
}

/// `stop_running` for `ServiceOptions`.
pub fn stop_of_service<'a>(
    runtime: Option<ServiceRuntime>,
    log: &'a dyn Fn(&str),
    follow: bool,
) -> BoxFuture<'a, io::Result<i32>> {
    Box::pin(stop_running(runtime, log, follow))
}

/// `asb engine` on Linux: `run` is `run_engine` with the options of the caller.
pub async fn main(args: &[&str], tools: &EngineTools<'_>, run: BoxFuture<'_, io::Result<()>>) -> io::Result<i32> {
    let &[command @ ("run" | "start" | "stop" | "status")] = args else {
        (tools.log_error)(USAGE);
        return Ok(2);
    };
    let running = |runtime: &ServiceRuntime| format!("ASB engine: running. PID {}, port {}", runtime.pid, runtime.port);
    match command {
        "run" => run.await.map(|()| 0),
        "start" => {
            let runtime = start_engine(tools).await?;
            (tools.log)(&format!("{}.", running(&runtime)));
            Ok(0)
        }
        "stop" => stop_running((tools.find)().await, tools.log, false).await,
        _ => {
            let Some(runtime) = (tools.find)().await else {
                (tools.log)("ASB engine: not running.");
                return Ok(1);
            };
            let main_pid = tools.systemctl(&["--user", "show", "-p", "MainPID", "--value", "asb.service"]).await;
            let is_service = main_pid == Some(runtime.pid.to_string());
            (tools.log)(&format!("{}, {}.", running(&runtime), if is_service { "user service" } else { "detached" }));
            Ok(0)
        }
    }
}
