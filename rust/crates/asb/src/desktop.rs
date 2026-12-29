//! `asb` with no command: opens the board (port of `scripts/asb-desktop.mjs`; `follow` has its follow mode).

use std::cell::{Cell, RefCell};
use std::future::{Future, pending, poll_fn};
use std::io::{self, PipeWriter, Write};
use std::pin::pin;
use std::process::Stdio;
use std::rc::Rc;
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::linux_system::{
    BoardCheck, BoardProbe, CachedBoardCheck, MSYS2_FOLDER, VERSION, board_check_file, cached_board_check,
    forget_board_check, library_folders, package_program, with_library_folder,
};
use asb_core::machine_group::object;
use asb_core::platform::{Env, Platform, env_text};
use asb_core::process::{ignored_output, run_command, start_with};
use asb_core::program;
use asb_core::resume::detach;
use asb_core::runtime_text::spawn_message;
use asb_engine::instance::{RequestOptions, ServiceRuntime, find_running_service, request_instance};
use tokio::process::{Child, Command};
use tokio::sync::{Notify, oneshot};
use tokio::task::{spawn_blocking, spawn_local};
use tokio::time::sleep;

use crate::engine::{EngineTools, FindFn, start_engine};
use crate::engine_windows::{self, WindowsTools, start_windows_engine};
use crate::icon::{IconOptions, register_app_icon};
use crate::service::BoxFuture;
use crate::signals::StopSignals;

/// A board that fails in its first 30 s still clears the saved board check and gives its exit code. After that the launcher ends.
const BOARD_WATCH: Duration = Duration::from_secs(30);

/// The window process.
pub trait Board {
    /// Text for its stdin. A window that ended before raises an error here; its exit reports it.
    fn write(&self, text: &str);
    fn close_input(&self);
    /// Asks a window that runs to end.
    fn end(&self);
    /// Waits for its end, one time: the exit code, or `None` for a signal.
    fn exit(self: Rc<Self>) -> BoxFuture<'static, Option<i32>>;
}

/// Starts the window; the folder of the board check goes first in its PATH.
pub type OpenBoardFn<'a> = &'a dyn Fn(Option<&str>) -> Result<Rc<dyn Board>, String>;

/// What the launcher uses.
#[derive(Clone, Copy)]
pub struct LauncherTools<'a> {
    pub env: &'a Env,
    pub platform: Platform,
    /// The path of `asb` in the address line, for the follow mode.
    pub program: &'a str,
    pub find: FindFn<'a>,
    /// Asks this engine to show a window of an open board: true when there is one.
    pub show_window: &'a dyn Fn(ServiceRuntime, &'static str) -> BoxFuture<'a, bool>,
    pub start_engine: &'a dyn Fn() -> BoxFuture<'a, io::Result<ServiceRuntime>>,
    pub check_board: &'a dyn Fn() -> BoxFuture<'a, io::Result<BoardCheck>>,
    pub forget_board: &'a dyn Fn() -> io::Result<()>,
    /// Its message, if there is one.
    pub register_icon: &'a dyn Fn() -> BoxFuture<'a, io::Result<Option<String>>>,
    pub open_board: OpenBoardFn<'a>,
    pub log: &'a dyn Fn(&str),
    pub log_error: &'a dyn Fn(&str),
}

struct Launcher<'a> {
    tools: LauncherTools<'a>,
    is_stopping: Cell<bool>,
    stopped: Notify,
    exit_code: Cell<i32>,
    /// While it runs.
    board: RefCell<Option<Rc<dyn Board>>>,
    /// The board goes on without the launcher.
    detached: Notify,
}

/// Opens the board: starts the engine when it is not running, then the native window as its client. `stop` ends when the user stops the launcher.
/// It gives the exit code.
pub async fn open(tools: LauncherTools<'_>, stop: impl Future<Output = ()>) -> i32 {
    let launcher = Launcher {
        tools,
        is_stopping: Cell::default(),
        stopped: Notify::new(),
        exit_code: Cell::default(),
        board: RefCell::default(),
        detached: Notify::new(),
    };
    let (opened, board) = oneshot::channel();
    let start = async {
        if let Err(error) = launcher.start(opened).await {
            launcher.fail(&error);
        }
    };
    let all = async { tokio::join!(start, launcher.watch(board)) };
    let stop = async {
        stop.await;
        launcher.stop(0);
        pending::<()>().await;
    };
    tokio::select! {
        biased;
        _ = all => {}
        () = stop => {}
    }
    launcher.exit_code.get()
}

impl Launcher<'_> {
    fn stop(&self, code: i32) {
        if self.is_stopping.replace(true) {
            return;
        }
        self.stopped.notify_one();
        self.exit_code.set(code);
        if let Some(board) = &*self.board.borrow() {
            // First the signal: at the end of stdin before an address, the board prints an error of its own.
            board.end();
            board.close_input();
        }
    }

    fn fail(&self, error: &io::Error) {
        let text = error.to_string();
        (self.tools.log_error)(&if text.starts_with("ASB cannot") {
            text
        } else {
            format!("ASB cannot start: {text}")
        });
        self.stop(1);
    }

    /// A board that fails may have lost its libraries after the check: the next start must probe again.
    fn forget_board(&self) {
        if let Err(error) = (self.tools.forget_board)() {
            (self.tools.log_error)(&format!("Cannot clear the saved board check: {error}"));
        }
    }

    /// Waits for the end of the board, if one starts.
    async fn watch(&self, board: oneshot::Receiver<Rc<dyn Board>>) {
        let Ok(board) = board.await else { return };
        tokio::select! {
            biased;
            code = board.exit() => {
                self.board.take();
                // A stop that the launcher asked for is no failure.
                if code != Some(0) && !self.is_stopping.get() {
                    self.forget_board();
                }
                self.stop(code.unwrap_or(1));
            }
            () = self.detached.notified() => {}
        }
    }

    async fn start(&self, opened: oneshot::Sender<Rc<dyn Board>>) -> io::Result<()> {
        let tools = &self.tools;
        if let Some(running) = (tools.find)().await {
            // The same names as the board: messages and usage open a second window, search focuses the board search.
            let wanted = env_text(tools.env, "ASB_OPEN_WINDOW");
            let kind = ["messages", "usage", "search"].into_iter().find(|kind| *kind == wanted).unwrap_or("board");
            // An open board shows the window itself, as for the tray; without one, this launcher opens a board.
            if (tools.show_window)(running, kind).await || self.is_stopping.get() {
                return Ok(());
            }
        }
        // The board check runs while the engine starts. Its result comes before the icon registration, so that a run without the window writes nothing.
        // A failed engine start stops the launcher at once, also while the check runs. The process ends after the check and takes signals until then.
        let (mut checked, mut engine) = ((tools.check_board)(), (tools.start_engine)());
        let mut service = None;
        let board = loop {
            tokio::select! {
                biased;
                started = &mut engine, if service.is_none() => match started {
                    Ok(started) => service = Some(Ok(started)),
                    Err(error) => {
                        self.fail(&error);
                        let _ = checked.await;
                        return Ok(());
                    }
                },
                board = &mut checked => break board?,
            }
        };
        // The start of the engine goes on during this step. If it fails here, the window still opens and then ends.
        if board.ok
            && !self.is_stopping.get()
            && !tools.platform.is_windows()
            && env_text(tools.env, "ASB_SYSTEM_INSTALL") != "1"
        {
            let mut registered = (tools.register_icon)();
            let registered = loop {
                tokio::select! {
                    biased;
                    started = &mut engine, if service.is_none() => service = Some(started),
                    registered = &mut registered => break registered,
                }
            };
            match registered {
                Ok(message) => message.iter().for_each(|message| (tools.log_error)(message)),
                Err(error) => (tools.log_error)(&format!("Cannot register the ASB icon: {error}")),
            }
        }
        let engine = async {
            match service {
                Some(started) => started,
                None => engine.await,
            }
        };
        if self.is_stopping.get() {
            // The start of an engine always goes to its end.
            let _ = engine.await;
            return Ok(());
        }
        if !board.ok {
            engine.await?;
            if !self.is_stopping.get() {
                (tools.log_error)(&format!(
                    "ASB runs without its window on this system: {} The engine runs for the phone and your other machines. Run asb doctor for details.",
                    board.reason
                ));
                self.stop(3);
            }
            return Ok(());
        }
        // The window starts while the engine starts, so that its slow GTK start overlaps the engine start. The argument "-" tells it to read the
        // engine URL and the source token from stdin: JSON lines, written when the engine is ready or restarts. Neither goes into an argument or a file.
        match (tools.open_board)(board.folder.as_deref()) {
            Ok(board) => {
                self.board.replace(Some(board.clone()));
                let _ = opened.send(board);
            }
            Err(message) => {
                (tools.log_error)(&format!("Cannot open the native ASB window: {message}. Use GTK4 and Libadwaita."));
                self.forget_board();
                self.stop(1);
            }
        }
        // A failed engine start stops the window through `open`.
        let service = engine.await?;
        let url = format!("http://127.0.0.1:{}", service.port);
        // A launcher that already stops (the window ended first) sends no address, but the line still names the engine.
        // The engine PID and the path of `asb` let the board run the follow mode when its engine goes away.
        let sent = self.board.borrow().clone().filter(|_| !self.is_stopping.get());
        if let Some(board) = &sent {
            let line = serde_json::json!({ "url": url, "token": service.source_token, "pid": service.pid, "node": tools.program });
            board.write(&format!("{}\n", js::stringify(&line)));
        }
        (tools.log)(&format!("ASB: {url}"));
        let Some(board) = sent else { return Ok(()) };
        tokio::select! {
            biased;
            () = self.stopped.notified() => {}
            () = sleep(BOARD_WATCH) => {
                board.close_input();
                self.board.take();
                self.detached.notify_one();
            }
        }
        Ok(())
    }
}

struct BoardProcess {
    input: RefCell<Option<PipeWriter>>,
    child: RefCell<Child>,
}

/// On Windows, a detached board does not share the console of the launcher, which ends with the launcher, so its output goes nowhere.
fn open_board_process(program: &str, env: &Env, platform: Platform) -> io::Result<BoardProcess> {
    let (reader, writer) = io::pipe()?;
    let mut command = Command::new(program);
    command.arg("-").env_clear().envs(env).stdin(reader);
    if platform.is_windows() {
        command.stdout(ignored_output()?).stderr(ignored_output()?);
        detach(command.as_std_mut());
    } else {
        command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    }
    let child = start_with(&mut command, Command::as_std_mut, Command::spawn)?;
    Ok(BoardProcess { input: Some(writer).into(), child: child.into() })
}

impl Board for BoardProcess {
    fn write(&self, text: &str) {
        if let Some(input) = &mut *self.input.borrow_mut() {
            // The pipe is empty and has room for the line, so this does not wait.
            let _ = input.write_all(text.as_bytes());
        }
    }

    fn close_input(&self) {
        self.input.take();
    }

    fn end(&self) {
        end_child(&mut self.child.borrow_mut());
    }

    fn exit(self: Rc<Self>) -> BoxFuture<'static, Option<i32>> {
        Box::pin(async move {
            // Each poll borrows the child again, so that `end` can signal it in between.
            let status = poll_fn(|context| pin!(self.child.borrow_mut().wait()).poll(context)).await;
            status.ok().and_then(|status| status.code())
        })
    }
}

/// `child.kill('SIGTERM')`. A child that ended has no ID.
fn end_child(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| rustix::process::Pid::from_raw(pid as i32)) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
    #[cfg(not(unix))]
    let _ = child.start_kill();
}

/// The board with the real engine, check, and window.
pub async fn main(env: &Env, home: &str, platform: Platform, root: &str, program: &str) -> io::Result<i32> {
    let mut signals = StopSignals::new()?;
    let stop = Rc::new(Notify::new());
    let signalled = stop.clone();
    // Until the end of the program: the first signal of each kind is taken, also after the stop began, and the next equal one ends the launcher.
    spawn_local(async move {
        loop {
            signals.next().await;
            signalled.notify_one();
        }
    });
    let find = || -> BoxFuture<'_, _> { Box::pin(find_running_service(env, platform, home)) };
    let show_window = |runtime: ServiceRuntime, kind: &'static str| -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let options = RequestOptions {
                method: "POST",
                body: Some(object([("window", Lossless::String(kind.into()))])),
                timeout: Duration::from_secs(5),
                ..RequestOptions::default()
            };
            let reply = request_instance(&runtime, "/api/engine/show-window", options).await;
            reply.is_ok_and(|reply| reply.status_code == 200 && reply.body.get("shown") == Some(&Lossless::Bool(true)))
        })
    };
    let tools = EngineTools::new(env, home, program, &find);
    let start_engine = || -> BoxFuture<'_, _> {
        Box::pin(async move {
            if !platform.is_windows() {
                return start_engine(&tools).await;
            }
            let engine = EngineTools { start_limit: engine_windows::START_LIMIT, ..tools };
            start_windows_engine(&WindowsTools { engine, run: &run_command, root }).await
        })
    };
    let check_board = || -> BoxFuture<'_, _> {
        let (env, tray) = (env.clone(), package_program(root, "asb-tray", platform));
        let check = move || {
            let folders = library_folders(&env, platform, MSYS2_FOLDER)?;
            let file = board_check_file(&env, platform)?;
            let probe = BoardProbe { env: &env, run: &run_command, program: &tray, folders: &folders };
            Ok(cached_board_check(CachedBoardCheck { probe, platform, file: &file, version: VERSION }))
        };
        Box::pin(async { spawn_blocking(check).await? })
    };
    let register_icon = || -> BoxFuture<'_, _> {
        let (env, home) = (env.clone(), home.to_owned());
        let register = move || {
            let launcher_executable = env.get("ASB_INSTALLED_LAUNCHER").map(String::as_str);
            let options = IconOptions { launcher_executable, ..IconOptions::new(&env, &home) };
            register_app_icon(&options).map(|icon| icon.message)
        };
        Box::pin(async { spawn_blocking(register).await? })
    };
    let board = package_program(root, "asb-board", platform);
    let open_board = |folder: Option<&str>| -> Result<Rc<dyn Board>, String> {
        match open_board_process(&board, &with_library_folder(env, folder), platform) {
            Ok(board) => Ok(Rc::new(board)),
            Err(error) => Err(spawn_message(&error, &board)),
        }
    };
    let tools = LauncherTools {
        env,
        platform,
        program,
        find: &find,
        show_window: &show_window,
        start_engine: &start_engine,
        check_board: &check_board,
        forget_board: &|| forget_board_check(&board_check_file(env, platform)?),
        register_icon: &register_icon,
        open_board: &open_board,
        log: &program::log,
        log_error: &program::log_error,
    };
    Ok(open(tools, stop.notified()).await)
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;

    use rustix::process::{Pid, getsid};

    use super::*;

    /// `asb-desktop.test.mjs` 525. The options of Windows run here too: a detached program has a session of its own.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_windows_board_starts_detached_with_no_output_and_the_linux_board_shares_the_launcher_output() {
        let output = |pid: &str, number: u32| fs::read_link(format!("/proc/{pid}/fd/{number}")).unwrap();
        for platform in [Platform::Linux, Platform::Windows] {
            let board = open_board_process("/bin/cat", &Env::new(), platform).unwrap();
            let pid = board.child.borrow().id().unwrap();
            let is_own_session = getsid(Pid::from_raw(pid as i32)).unwrap() != getsid(None).unwrap();
            assert_eq!(is_own_session, platform.is_windows());
            for number in [1, 2] {
                let expected = if platform.is_windows() { "/dev/null".into() } else { output("self", number) };
                assert_eq!(output(&pid.to_string(), number), expected);
            }
            assert!(output(&pid.to_string(), 0).to_str().unwrap().starts_with("pipe:"));
            // The end of its stdin ends `cat`.
            board.close_input();
            assert_eq!(Rc::new(board).exit().await, Some(0));
        }
    }
}
