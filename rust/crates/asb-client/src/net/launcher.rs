//! The start of the board before the engine is ready (the address argument is `-`), and the search for an engine that has moved.

use std::io::{self, Read, Write, stderr};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use asb_core::program;
use serde_json::json;

pub use super::cli::{EngineAddress, FollowReply};
use super::cli::{follow_reply, launcher_address};
use super::start_thread;
use crate::logic::py;

/// The start asks for the engine's saved list too: a restarted engine answers at once, and an older engine ignores the query.
pub const FIRST_DASHBOARD: &str = "/api/dashboard?stale=1";
/// The time between two follow helpers for a lost engine, after an answer without a change.
pub const FOLLOW_WAIT: Duration = Duration::from_secs(30);
pub const LINE_LIMIT: usize = 4096;

pub type Fetch<D> = Box<dyn FnOnce(&str, &str) -> Result<D, String> + Send>;
pub type Follow = Box<dyn Fn(&str, &str) -> Result<Vec<u8>, String> + Send + Sync>;

/// What the start does outside of this module. Each call is in a thread of the start.
pub struct LauncherHooks<D> {
    /// Takes the source token of the first engine for all requests.
    pub set_token: Box<dyn Fn(&str) + Send>,
    /// Asks the base URL for the route [`FIRST_DASHBOARD`].
    pub fetch: Fetch<D>,
    /// Runs the follow mode of the program from the launcher with the request line, and gives its output (`cli::follow_engine`).
    pub follow: Follow,
    pub follow_wait: Duration,
}

/// What the start tells the application after the first address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LauncherEvent {
    /// The engine is at another address or has another token.
    Moved { base: String, token: String },
    /// The engine quit for good.
    Quit,
}

type Sink = Box<dyn Fn(LauncherEvent) + Send>;
type Delivery<D> = Box<dyn FnOnce(Result<D, String>) + Send>;

/// The engine of a launcher that exits after the start; the board then follows a restarted engine itself.
struct Followed {
    pid: u32,
    token: String,
}

struct State<D> {
    /// The result of the first request until a window takes it
    dashboard: Option<Result<D, String>>,
    waiting: Option<Delivery<D>>,
    is_delivered: bool,
    sink: Option<Sink>,
    /// The addresses from before the application was ready
    pending: Vec<(String, String)>,
    /// `None` for a line of an older launcher without a PID
    engine: Option<Followed>,
    /// The program of the first line. `None` for an older launcher without one
    program: Option<String>,
    is_following: bool,
    follow_after: Option<Instant>,
    /// After an `alive` answer, the next connected stream asks again: a stopping engine can live on after it closed its streams.
    recheck: bool,
    connected_during_follow: bool,
}

impl<D> State<D> {
    /// Sends a new engine address to the application.
    fn moved(&mut self, base: String, token: String) {
        match &self.sink {
            Some(send) => send(LauncherEvent::Moved { base, token }),
            None => self.pending.push((base, token)),
        }
    }
}

struct Shared<D> {
    /// The engine URL, or why there is none
    address: OnceLock<Result<String, String>>,
    state: Mutex<State<D>>,
    follow: Follow,
    follow_wait: Duration,
}

/// The engine address when the launcher starts the board before the engine is ready. The launcher writes JSON address lines to stdin when the
/// engine is ready or restarts. A thread reads it and then loads the first dashboard, so that the wait for the engine and the request overlap the
/// start of GTK and the window build.
pub struct LauncherStart<D> {
    shared: Arc<Shared<D>>,
}

impl<D: Send + 'static> LauncherStart<D> {
    /// An error when the system gives no thread, as for `start`.
    pub fn from_stdin(hooks: LauncherHooks<D>) -> io::Result<Self> {
        Self::start(std::io::stdin(), hooks)
    }

    pub fn start(input: impl Read + Send + 'static, hooks: LauncherHooks<D>) -> io::Result<Self> {
        let LauncherHooks { set_token, fetch, follow, follow_wait } = hooks;
        let state = State {
            dashboard: None,
            waiting: None,
            is_delivered: false,
            sink: None,
            pending: Vec::new(),
            engine: None,
            program: None,
            is_following: false,
            follow_after: None,
            recheck: false,
            connected_during_follow: false,
        };
        let shared = Arc::new(Shared { address: OnceLock::new(), state: Mutex::new(state), follow, follow_wait });
        let reader = shared.clone();
        start_thread(move || reader.run(Lines::new(input), &set_token, fetch))?;
        Ok(Self { shared })
    }

    /// The engine URL, as soon as the launcher has written it. An error when it never does.
    pub fn address(&self) -> Result<String, String> {
        self.shared.address.wait().clone()
    }

    /// The program that runs `asb` commands, from the first line of the launcher. `None` before that line, and for an older launcher.
    pub fn program(&self) -> Option<String> {
        self.shared.state().program.clone()
    }

    /// Gives the result of the first request to `send` once, when the request ends (at once when it has ended), and keeps nothing after that.
    /// `false` when an earlier call took the result: the caller then asks for the first dashboard itself.
    pub fn deliver(&self, send: impl FnOnce(Result<D, String>) + Send + 'static) -> bool {
        let mut state = self.shared.state();
        if state.is_delivered {
            return false;
        }
        state.is_delivered = true;
        match state.dashboard.take() {
            Some(dashboard) => {
                drop(state);
                send(dashboard);
            }
            None => state.waiting = Some(Box::new(send)),
        }
        true
    }

    /// Sends each new address, also those from before this call. `send` is called with a lock, so it must not call the start.
    pub fn reconnect(&self, send: impl Fn(LauncherEvent) + Send + 'static) {
        let mut state = self.shared.state();
        for (base, token) in std::mem::take(&mut state.pending) {
            send(LauncherEvent::Moved { base, token });
        }
        state.sink = Some(Box::new(send));
    }

    /// The event stream of the board lost the engine. With a launcher that has ended, a short program says whether the engine still runs, moved, or
    /// quit. One helper runs at a time, and after an answer without a change the next one waits 30 s.
    pub fn lost(&self) {
        let mut state = self.shared.state();
        let must_wait = state.follow_after.is_some_and(|after| Instant::now() < after);
        if state.engine.is_none() || state.program.is_none() || state.is_following || must_wait {
            return;
        }
        state.recheck = false;
        self.shared.start_follow(&mut state, false);
    }

    /// The event stream of the board connected. After an `alive` answer, the stream may have found a new engine on the same port: the helper runs
    /// once more, with no 30 s wait.
    pub fn connected(&self) {
        let mut state = self.shared.state();
        if state.is_following {
            state.connected_during_follow = true;
        } else if std::mem::take(&mut state.recheck) {
            self.shared.start_follow(&mut state, true);
        }
    }

    /// A follow helper runs.
    pub fn is_following(&self) -> bool {
        self.shared.state().is_following
    }
}

impl<D: Send + 'static> Shared<D> {
    fn state(&self) -> MutexGuard<'_, State<D>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run<R: Read>(&self, mut lines: Lines<R>, set_token: &dyn Fn(&str), fetch: Fetch<D>) {
        let base = match launcher_address(&lines.next(true).unwrap_or_default()) {
            Ok(EngineAddress { base, token, pid, program }) => {
                set_token(&token);
                let mut state = self.state();
                state.engine = pid.map(|pid| Followed { pid, token });
                state.program = program;
                drop(state);
                let _ = self.address.set(Ok(base.clone()));
                base
            }
            Err(problem) => {
                let _ = self.address.set(Err(problem));
                return;
            }
        };
        // After an error of the program itself the window tries again by itself.
        let dashboard = catch_unwind(AssertUnwindSafe(|| fetch(&base, FIRST_DASHBOARD)))
            .unwrap_or_else(|_| Err("Cannot load sessions.".into()));
        let mut state = self.state();
        match state.waiting.take() {
            Some(send) => {
                drop(state);
                send(dashboard);
            }
            None => {
                state.dashboard = Some(dashboard);
                drop(state);
            }
        }
        while let Some(line) = lines.next(false) {
            if let Ok(address) = launcher_address(&line) {
                self.state().moved(address.base, address.token);
            }
        }
    }

    /// Starts one helper run.
    fn start_follow(self: &Arc<Self>, state: &mut State<D>, is_recheck: bool) {
        let (Some(Followed { pid, token }), Some(program)) = (&state.engine, &state.program) else { return };
        let request = py::json_dumps(&json!({ "pid": pid, "token": token }));
        let (program, shared) = (program.clone(), self.clone());
        state.is_following = true;
        state.connected_during_follow = false;
        // As in the baseline, without a thread the board follows its engine no more.
        let _ = start_thread(move || shared.follow(&program, &request, is_recheck));
    }

    fn follow(self: &Arc<Self>, program: &str, request: &str, is_recheck: bool) {
        let reply = (self.follow)(program, request).and_then(|output| follow_reply(&output));
        // As in the baseline, a stderr that fails ends this thread, and the board follows its engine no more.
        if let Err(error) = &reply {
            let line = format!("ASB cannot follow its engine: {error}");
            if writeln!(stderr(), "{line}").is_err() {
                // The end of the program tries this text again.
                return program::log_error(&line);
            }
        }
        let mut state = self.state();
        state.is_following = false;
        match reply {
            Ok(FollowReply::Moved { base, token, pid }) => {
                if let Some(engine) = &mut state.engine {
                    (engine.pid, engine.token) = (pid, token.clone());
                }
                state.moved(base, token);
            }
            Ok(FollowReply::Quit) => {
                if let Some(send) = &state.sink {
                    send(LauncherEvent::Quit);
                }
            }
            _ if is_recheck => {}
            reply => {
                // The stream tries again each 5 s by itself.
                state.follow_after = Some(Instant::now() + self.follow_wait);
                if reply.is_ok() && state.connected_during_follow {
                    self.start_follow(&mut state, true);
                } else {
                    state.recheck = reply.is_ok();
                }
            }
        }
    }
}

/// The lines of the launcher, of at most 4096 bytes. A longer line is an empty one.
struct Lines<R> {
    input: R,
    buffer: Vec<u8>,
}

impl<R: Read> Lines<R> {
    fn new(input: R) -> Self {
        Self { input, buffer: Vec::new() }
    }

    /// `None` at the end of the input. The first line can end there; a later one without its line end is not complete.
    fn next(&mut self, is_first: bool) -> Option<Vec<u8>> {
        let mut is_oversized = false;
        loop {
            if let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
                let rest = self.buffer.split_off(end + 1);
                let mut line = std::mem::replace(&mut self.buffer, rest);
                line.pop();
                return Some(if is_oversized || line.len() > LINE_LIMIT { Vec::new() } else { line });
            }
            if self.buffer.len() > LINE_LIMIT {
                is_oversized = true;
                self.buffer.clear();
            }
            let mut chunk = [0; LINE_LIMIT];
            match self.input.read(&mut chunk) {
                Ok(0) => {
                    let line = std::mem::take(&mut self.buffer);
                    let is_line = is_first && !is_oversized && (1..=LINE_LIMIT).contains(&line.len());
                    return is_line.then_some(line);
                }
                Ok(size) => self.buffer.extend_from_slice(&chunk[..size]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }
}
