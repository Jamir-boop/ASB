//! `test/asb-desktop.test.mjs`: the launcher with fakes, and the follow mode of the board. `process/` has the tests with real programs.
//! "a failed asb-engine.mjs import ends the launcher ..." has no port: there is no module to load. "launcher exit ... stops its synthetic native
//! process" is a signal here (`process/oracle.rs`), because the launcher has no other end while its board runs.

use std::cell::{Cell, RefCell};
use std::future::{Future, pending, ready};
use std::io;
use std::rc::Rc;
use std::time::Duration;

use asb::desktop::{Board, LauncherTools, open};
use asb::follow::{FollowState, FollowTools, OldEngine, follow_engine, read_old_engine};
use asb::instance::{QuitMarker, ServiceRuntime};
use asb::service::BoxFuture;
use asb_core::js::{self, Lossless};
use asb_core::linux_system::{BoardCheck, BoardVersions};
use asb_core::platform::{Env, Platform};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, oneshot};
use tokio::time::Instant;

const ADDRESS_LINE: &str =
    "{\"url\":\"http://127.0.0.1:23456\",\"token\":\"service-token\",\"pid\":12,\"node\":\"/opt/asb/bin/asb\"}\n";
const NO_ENGINE: &str = "ASB cannot start its engine. See /x/engine.log.";

/// Runs with a clock that moves only when nothing else goes on.
fn run_paused<T>(future: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(future))
}

fn env_of(values: &[(&str, &str)]) -> Env {
    values.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

fn engine() -> ServiceRuntime {
    ServiceRuntime { pid: 12, port: 23456, source_token: "service-token".into() }
}

fn good_check() -> BoardCheck {
    BoardCheck { ok: true, versions: BoardVersions::default(), reason: String::new(), folder: None }
}

/// The window stand-in: it keeps what the launcher writes.
#[derive(Default)]
struct FakeBoard {
    written: RefCell<Vec<String>>,
    is_input_closed: Cell<bool>,
    /// It got its signal while its input was open.
    ended_first: Cell<bool>,
    ends: Cell<usize>,
    /// Waits until a test ends the window.
    exit: RefCell<Option<oneshot::Receiver<Option<i32>>>>,
}

impl Board for FakeBoard {
    fn write(&self, text: &str) {
        self.written.borrow_mut().push(text.into());
    }
    fn close_input(&self) {
        self.is_input_closed.set(true);
    }
    fn end(&self) {
        self.ends.set(self.ends.get() + 1);
        self.ended_first.set(!self.is_input_closed.get());
    }
    fn exit(self: Rc<Self>) -> BoxFuture<'static, Option<i32>> {
        let exit = self.exit.take();
        Box::pin(async move {
            match exit {
                Some(exit) => exit.await.unwrap(),
                None => pending().await,
            }
        })
    }
}

/// One start of the launcher. Each part has a stand-in, and `events` has their calls in order.
struct World {
    env: Env,
    platform: Platform,
    running: Option<ServiceRuntime>,
    is_shown: bool,
    engine: RefCell<BoxFuture<'static, io::Result<ServiceRuntime>>>,
    check: RefCell<BoxFuture<'static, io::Result<BoardCheck>>>,
    forget_error: Option<&'static str>,
    icon: Result<Option<&'static str>, &'static str>,
    /// The icon step waits for it, as on a slow disk.
    icon_ends: RefCell<Option<oneshot::Receiver<()>>>,
    open_error: Option<&'static str>,
    board: Rc<FakeBoard>,
    /// Ends the window.
    exit: RefCell<Option<oneshot::Sender<Option<i32>>>>,
    /// Each new window.
    opened: Notify,
    stop: Notify,
    events: RefCell<Vec<String>>,
    printed: RefCell<Vec<String>>,
    errors: RefCell<Vec<String>>,
    /// The time from the start to the end.
    lasted: Cell<Duration>,
}

impl World {
    fn new(env: &[(&str, &str)]) -> Self {
        let (exit, exited) = oneshot::channel();
        let board = Rc::new(FakeBoard { exit: Some(exited).into(), ..FakeBoard::default() });
        Self {
            env: env_of(env),
            platform: Platform::Linux,
            running: None,
            is_shown: false,
            engine: RefCell::new(Box::pin(ready(Ok(engine())))),
            check: RefCell::new(Box::pin(ready(Ok(good_check())))),
            forget_error: None,
            icon: Ok(None),
            icon_ends: RefCell::default(),
            open_error: None,
            board,
            exit: Some(exit).into(),
            opened: Notify::new(),
            stop: Notify::new(),
            events: RefCell::default(),
            printed: RefCell::default(),
            errors: RefCell::default(),
            lasted: Cell::default(),
        }
    }

    /// A start with no icon.
    fn installed() -> Self {
        Self::new(&[("ASB_SYSTEM_INSTALL", "1")])
    }

    fn event(&self, event: &str) {
        self.events.borrow_mut().push(event.into());
    }

    fn end_window(&self, code: Option<i32>) {
        self.exit.take().unwrap().send(code).unwrap();
    }

    async fn run(&self) -> i32 {
        let find = || -> BoxFuture<'_, _> {
            Box::pin(async {
                settle().await;
                self.running.clone()
            })
        };
        let show_window = |runtime: ServiceRuntime, kind: &'static str| -> BoxFuture<'_, bool> {
            assert_eq!(Some(runtime), self.running);
            self.event(&format!("show {kind}"));
            Box::pin(async { self.is_shown })
        };
        let start_engine = || -> BoxFuture<'_, _> {
            let engine = self.engine.replace(Box::pin(pending()));
            self.event("engine");
            engine
        };
        let check_board = || -> BoxFuture<'_, _> {
            let check = self.check.replace(Box::pin(pending()));
            self.event("board");
            check
        };
        let forget_board = || {
            self.event("forget");
            self.forget_error.map_or(Ok(()), |error| Err(io::Error::other(error)))
        };
        let register_icon = || -> BoxFuture<'_, _> {
            self.event("icon");
            let ends = self.icon_ends.take();
            Box::pin(async {
                if let Some(ends) = ends {
                    ends.await.unwrap();
                }
                self.icon.map(|message| message.map(str::to_owned)).map_err(io::Error::other)
            })
        };
        let open_board = |folder: Option<&str>| -> Result<Rc<dyn Board>, String> {
            self.event(&format!("window {}", folder.unwrap_or("-")));
            self.opened.notify_one();
            self.open_error.map_or(Ok(self.board.clone()), |error| Err(error.into()))
        };
        let tools = LauncherTools {
            env: &self.env,
            platform: self.platform,
            program: "/opt/asb/bin/asb",
            find: &find,
            show_window: &show_window,
            start_engine: &start_engine,
            check_board: &check_board,
            forget_board: &forget_board,
            register_icon: &register_icon,
            open_board: &open_board,
            log: &|line| self.printed.borrow_mut().push(line.into()),
            log_error: &|line| self.errors.borrow_mut().push(line.into()),
        };
        let start = Instant::now();
        let code = open(tools, self.stop.notified()).await;
        self.lasted.set(start.elapsed());
        code
    }

    fn written(&self) -> Vec<String> {
        self.board.written.borrow().clone()
    }
}

/// Lets each other task go on until it waits.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[test]
fn the_window_gets_the_engine_url_and_token_on_stdin_and_its_exit_code_without_stopping_the_engine() {
    run_paused(async {
        let world = World::new(&[]);
        let act = async {
            world.opened.notified().await;
            settle().await;
            // The first JSON line has the engine PID and the path of `asb` for the follow mode of the board.
            assert_eq!(world.written(), [ADDRESS_LINE]);
            assert!(!world.board.is_input_closed.get());
            world.end_window(Some(3));
        };
        assert_eq!(tokio::join!(world.run(), act).0, 3);
        assert_eq!(*world.events.borrow(), ["board", "engine", "icon", "window -", "forget"]);
        assert_eq!(*world.printed.borrow(), ["ASB: http://127.0.0.1:23456"]);
        assert_eq!(world.lasted.get(), Duration::ZERO);
    });
}

#[test]
fn a_running_engine_shows_the_open_board_and_without_one_leaves_the_normal_start() {
    run_paused(async {
        for (wanted, kind) in
            [("messages", "messages"), ("usage", "usage"), ("search", "search"), ("", "board"), ("other", "board")]
        {
            for is_shown in [true, false] {
                let mut world = World::new(&[("ASB_OPEN_WINDOW", wanted), ("ASB_SYSTEM_INSTALL", "1")]);
                (world.running, world.is_shown) = (Some(engine()), is_shown);
                world.end_window(Some(0));
                assert_eq!(world.run().await, 0);
                let show = format!("show {kind}");
                // A click that only shows the open board starts no engine, no check, and no window.
                let expected: &[&str] = if is_shown { &[&show] } else { &[&show, "board", "engine", "window -"] };
                assert_eq!(*world.events.borrow(), expected, "{wanted} {is_shown}");
            }
        }
    });
}

#[test]
fn a_failed_board_check_keeps_the_engine_registers_nothing_opens_no_window_and_exits_3() {
    run_paused(async {
        for platform in [Platform::Linux, Platform::Windows] {
            let mut world = World::new(&[]);
            world.platform = platform;
            let reason = "GTK 4 is not installed. Libadwaita is not installed.".to_owned();
            world.check = RefCell::new(Box::pin(ready(Ok(BoardCheck { ok: false, reason, ..good_check() }))));
            assert_eq!(world.run().await, 3);
            assert_eq!(*world.events.borrow(), ["board", "engine"]);
            assert_eq!(
                *world.errors.borrow(),
                [
                    "ASB runs without its window on this system: GTK 4 is not installed. Libadwaita is not installed. The engine runs for the phone \
                     and your other machines. Run asb doctor for details."
                ]
            );
            // An engine that does not start then has its own message and exit code.
            let world = World {
                check: RefCell::new(Box::pin(ready(Ok(BoardCheck { ok: false, ..good_check() })))),
                engine: RefCell::new(Box::pin(ready(Err(io::Error::other(NO_ENGINE))))),
                ..World::new(&[])
            };
            assert_eq!((world.run().await, world.errors.take()), (1, vec![NO_ENGINE.to_owned()]));
        }
    });
}

#[test]
fn on_each_system_the_launcher_picks_the_icon_rule_and_the_library_folder_of_the_window() {
    run_paused(async {
        for (platform, installed, events) in [
            (Platform::Linux, "", &["board", "engine", "icon", "window C:\\gtk"][..]),
            (Platform::Linux, "1", &["board", "engine", "window C:\\gtk"]),
            (Platform::Windows, "", &["board", "engine", "window C:\\gtk"]),
        ] {
            let mut world = World::new(&[("ASB_SYSTEM_INSTALL", installed)]);
            world.platform = platform;
            let check = BoardCheck { folder: Some("C:\\gtk".into()), ..good_check() };
            world.check = RefCell::new(Box::pin(ready(Ok(check))));
            world.end_window(Some(0));
            assert_eq!(world.run().await, 0);
            assert_eq!(*world.events.borrow(), events);
        }
    });
}

#[test]
fn an_engine_that_cannot_start_after_the_window_started_stops_the_window_prints_once_exits_1_and_sends_no_address() {
    run_paused(async {
        let mut world = World::installed();
        let (fail, failed) = oneshot::channel();
        world.engine = RefCell::new(Box::pin(async { failed.await.unwrap() }));
        let act = async {
            world.opened.notified().await;
            assert!(world.errors.borrow().is_empty());
            fail.send(Err(io::Error::other(NO_ENGINE))).unwrap();
            settle().await;
            assert_eq!(*world.errors.borrow(), [NO_ENGINE]);
            assert_eq!((world.board.ends.get(), world.board.is_input_closed.get()), (1, true));
            assert!(world.board.ended_first.get());
            // The stopped window ends with the signal of the stop: that is no board failure, and it keeps the exit code.
            world.end_window(None);
        };
        assert_eq!(tokio::join!(world.run(), act).0, 1);
        assert!(world.written().is_empty());
        assert_eq!(*world.events.borrow(), ["board", "engine", "window -"]);
        assert_eq!(world.lasted.get(), Duration::ZERO);
    });
}

#[test]
fn the_window_starts_before_the_engine_is_ready_and_gets_the_address_when_the_engine_is_ready() {
    run_paused(async {
        let mut world = World::installed();
        let ((engine_starts, started), (check, checked)) = (oneshot::channel(), oneshot::channel());
        world.engine = RefCell::new(Box::pin(async { Ok(started.await.unwrap()) }));
        world.check = RefCell::new(Box::pin(async { Ok(checked.await.unwrap()) }));
        let act = async {
            settle().await;
            assert_eq!(*world.events.borrow(), ["board", "engine"]);
            // The good board check starts the window while the engine still starts: it has no address yet.
            check.send(good_check()).unwrap();
            settle().await;
            assert_eq!(*world.events.borrow(), ["board", "engine", "window -"]);
            assert!(world.written().is_empty() && world.printed.borrow().is_empty());
            engine_starts.send(engine()).unwrap();
            settle().await;
            assert_eq!(world.written(), [ADDRESS_LINE]);
            assert_eq!(*world.printed.borrow(), ["ASB: http://127.0.0.1:23456"]);
            world.end_window(Some(3));
        };
        assert_eq!(tokio::join!(world.run(), act).0, 3);
    });
}

#[test]
fn a_window_that_ends_before_the_engine_is_ready_keeps_its_exit_code_clears_the_saved_board_check_and_gets_no_address()
{
    run_paused(async {
        let mut world = World::installed();
        let (engine_starts, started) = oneshot::channel();
        world.engine = RefCell::new(Box::pin(async { Ok(started.await.unwrap()) }));
        let act = async {
            world.opened.notified().await;
            world.end_window(Some(1));
            settle().await;
            assert_eq!(world.events.borrow().last().unwrap(), "forget");
            engine_starts.send(engine()).unwrap();
        };
        assert_eq!(tokio::join!(world.run(), act).0, 1);
        // The ended window gets no address and the launcher starts no watch, but the line still names the engine.
        assert!(world.written().is_empty());
        assert_eq!(*world.printed.borrow(), ["ASB: http://127.0.0.1:23456"]);
        assert_eq!(world.lasted.get(), Duration::ZERO);
    });
}

/// Also "an engine that cannot start while the board check runs prints one message, and the late board failure is not unhandled".
#[test]
fn an_engine_that_cannot_start_before_the_board_check_ends_opens_no_window() {
    run_paused(async {
        for (error, message) in [(NO_ENGINE, NO_ENGINE), ("spawn EINVAL", "ASB cannot start: spawn EINVAL")] {
            let mut world = World::new(&[]);
            world.engine = RefCell::new(Box::pin(ready(Err(io::Error::other(error)))));
            // The process ends after the check, and a stop in that time changes nothing.
            world.check = RefCell::new(Box::pin(async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Err(io::Error::other("Late board failure"))
            }));
            let act = async {
                for _ in 0..2 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    world.stop.notify_one();
                }
            };
            assert_eq!(tokio::join!(world.run(), act).0, 1);
            assert_eq!(world.lasted.get(), Duration::from_secs(3));
            assert_eq!(*world.errors.borrow(), [message]);
            assert_eq!(*world.events.borrow(), ["board", "engine"]);
        }
    });
}

#[test]
fn icon_registration_failure_keeps_its_message_and_still_launches_the_window() {
    run_paused(async {
        for (icon, message) in [
            (Err("Synthetic registration failure"), "Cannot register the ASB icon: Synthetic registration failure"),
            (Ok(Some("ASB kept another file.")), "ASB kept another file."),
        ] {
            let world = World { icon, ..World::new(&[]) };
            world.end_window(Some(0));
            assert_eq!(world.run().await, 0);
            assert_eq!(*world.errors.borrow(), [message]);
            assert_eq!(*world.events.borrow(), ["board", "engine", "icon", "window -"]);
            assert_eq!(*world.printed.borrow(), ["ASB: http://127.0.0.1:23456"]);
        }
    });
}

#[test]
fn a_stop_during_the_board_check_cannot_launch_a_window_later() {
    run_paused(async {
        let mut world = World::installed();
        let ((engine_starts, started), (check, checked)) = (oneshot::channel(), oneshot::channel());
        world.engine = RefCell::new(Box::pin(async { started.await.unwrap() }));
        world.check = RefCell::new(Box::pin(async { Ok(checked.await.unwrap()) }));
        let is_over = Cell::new(false);
        let act = async {
            settle().await;
            world.stop.notify_one();
            settle().await;
            check.send(good_check()).unwrap();
            settle().await;
            assert!(!is_over.get(), "the start of the engine goes to its end");
            engine_starts.send(Err(io::Error::other(NO_ENGINE))).unwrap();
        };
        let run = async {
            let code = world.run().await;
            is_over.set(true);
            code
        };
        assert_eq!(tokio::join!(run, act).0, 0);
        assert_eq!(*world.events.borrow(), ["board", "engine"]);
        assert!(world.errors.borrow().is_empty() && world.printed.borrow().is_empty());
    });
}

/// No baseline test: `scripts/asb-desktop.mjs:71`.
#[test]
fn a_stop_during_the_icon_step_cannot_launch_a_window_later() {
    run_paused(async {
        let mut world = World::new(&[]);
        let ((engine_starts, started), (icon_ends, ended)) = (oneshot::channel(), oneshot::channel());
        world.engine = RefCell::new(Box::pin(async { Ok(started.await.unwrap()) }));
        world.icon_ends = RefCell::new(Some(ended));
        world.icon = Ok(Some("ASB kept another file."));
        let act = async {
            settle().await;
            world.stop.notify_one();
            settle().await;
            icon_ends.send(()).unwrap();
            settle().await;
            assert_eq!(*world.errors.borrow(), ["ASB kept another file."]);
            engine_starts.send(engine()).unwrap();
        };
        let run = async { tokio::join!(world.run(), act).0 };
        let end = tokio::time::timeout(Duration::from_secs(60), run).await;
        assert_eq!(*world.events.borrow(), ["board", "engine", "icon"]);
        assert_eq!(end, Ok(0));
        assert!(world.printed.borrow().is_empty());
    });
}

/// No baseline test: 1.26.0 waits for the engine only after it started the window.
#[test]
fn the_engine_start_goes_on_during_the_icon_step_and_its_failure_ends_the_window_that_then_opens() {
    run_paused(async {
        let mut world = World::new(&[]);
        let (engine_ends, ended) = oneshot::channel();
        world.engine = RefCell::new(Box::pin(async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            engine_ends.send(()).unwrap();
            Err(io::Error::other(NO_ENGINE))
        }));
        world.icon_ends = RefCell::new(Some(ended));
        let act = async {
            world.opened.notified().await;
            settle().await;
            assert_eq!(world.board.ends.get(), 1);
            world.end_window(None);
        };
        let run = async { tokio::join!(world.run(), act).0 };
        assert_eq!(tokio::time::timeout(Duration::from_secs(60), run).await, Ok(1));
        assert_eq!(*world.events.borrow(), ["board", "engine", "icon", "window -"]);
        assert_eq!(*world.errors.borrow(), [NO_ENGINE]);
        assert!(world.written().is_empty());
    });
}

/// No baseline test: 1.26.0 looks at the stop only after the answer of a running engine.
#[test]
fn a_stop_while_the_launcher_asks_a_running_engine_ends_it_and_without_one_the_engine_still_starts() {
    run_paused(async {
        for is_running in [true, false] {
            let mut world = World::installed();
            world.running = is_running.then(engine);
            world.stop.notify_one();
            assert_eq!(world.run().await, 0);
            let events: &[&str] = if is_running { &["show board"] } else { &["board", "engine"] };
            assert_eq!(*world.events.borrow(), events);
        }
    });
}

#[test]
fn a_stop_during_engine_startup_stops_the_window_that_already_started_and_the_engine_address_is_never_sent() {
    run_paused(async {
        let mut world = World::installed();
        let (engine_starts, started) = oneshot::channel();
        world.engine = RefCell::new(Box::pin(async { Ok(started.await.unwrap()) }));
        let act = async {
            world.opened.notified().await;
            world.stop.notify_one();
            settle().await;
            assert_eq!(world.board.ends.get(), 1);
            engine_starts.send(engine()).unwrap();
            settle().await;
            assert_eq!(*world.printed.borrow(), ["ASB: http://127.0.0.1:23456"]);
            world.end_window(None);
        };
        assert_eq!(tokio::join!(world.run(), act).0, 0);
        assert!(world.written().is_empty());
        assert_eq!(world.lasted.get(), Duration::ZERO);
    });
}

#[test]
fn thirty_s_after_the_address_line_the_launcher_ends_stdin_lets_the_board_run_and_exits_0() {
    run_paused(async {
        for platform in [Platform::Linux, Platform::Windows] {
            let mut world = World::installed();
            world.platform = platform;
            assert_eq!(world.run().await, 0);
            assert_eq!(world.lasted.get(), Duration::from_secs(30));
            assert_eq!(world.written(), [ADDRESS_LINE]);
            // The end of the launcher does not stop the board or touch the saved check.
            assert_eq!((world.board.is_input_closed.get(), world.board.ends.get()), (true, 0));
            assert_eq!(*world.events.borrow(), ["board", "engine", "window -"]);
        }
    });
}

/// Also "a window that exits by itself clears the 30 s timer" and "a stop in the first 30 s on Windows still ends the detached board".
#[test]
fn the_end_of_the_board_decides_the_exit_code_and_a_failure_clears_the_saved_board_check() {
    run_paused(async {
        for (exit, has_failed, code) in [(Some(0), false, 0), (Some(3), true, 3), (Some(1), true, 1), (None, true, 1)] {
            let world = World::installed();
            let act = async {
                world.opened.notified().await;
                tokio::time::sleep(Duration::from_secs(29)).await;
                world.end_window(exit);
            };
            assert_eq!(tokio::join!(world.run(), act).0, code, "{exit:?}");
            assert_eq!(world.events.borrow().contains(&"forget".to_owned()), has_failed, "{exit:?}");
            assert_eq!(world.lasted.get(), Duration::from_secs(29));
        }
        // A window that does not start.
        let world = World { open_error: Some("spawn /opt/asb/bin/asb-board ENOENT"), ..World::installed() };
        assert_eq!(world.run().await, 1);
        assert_eq!(
            *world.errors.borrow(),
            ["Cannot open the native ASB window: spawn /opt/asb/bin/asb-board ENOENT. Use GTK4 and Libadwaita."]
        );
        assert_eq!(*world.events.borrow(), ["board", "engine", "window -", "forget"]);
        assert_eq!(*world.printed.borrow(), ["ASB: http://127.0.0.1:23456"]);
        // A stop of the user in the first 30 s.
        for platform in [Platform::Linux, Platform::Windows] {
            let world = World { platform, ..World::installed() };
            let act = async {
                world.opened.notified().await;
                tokio::time::sleep(Duration::from_secs(29)).await;
                world.stop.notify_one();
                settle().await;
                assert_eq!((world.board.ends.get(), world.board.is_input_closed.get()), (1, true));
                assert!(world.board.ended_first.get());
                world.end_window(None);
            };
            assert_eq!(tokio::join!(world.run(), act).0, 0);
            assert!(!world.events.borrow().contains(&"forget".to_owned()));
        }
    });
}

#[test]
fn an_error_while_the_saved_board_check_is_cleared_prints_one_warning_and_keeps_the_exit_code_of_the_board() {
    run_paused(async {
        let world = World { forget_error: Some("EPERM: operation not permitted"), ..World::installed() };
        world.end_window(Some(3));
        assert_eq!(world.run().await, 3);
        assert_eq!(*world.errors.borrow(), ["Cannot clear the saved board check: EPERM: operation not permitted"]);
    });
}

fn old_engine() -> ServiceRuntime {
    ServiceRuntime { pid: 10, port: 10001, source_token: "a".repeat(64) }
}

fn new_engine() -> ServiceRuntime {
    ServiceRuntime { pid: 20, port: 10002, source_token: "b".repeat(64) }
}

fn marker_of(token: &str) -> QuitMarker {
    let token = Sha256::digest(token).iter().map(|byte| format!("{byte:02x}")).collect();
    QuitMarker { schema: 1, token }
}

/// The follow mode with fakes: the state, the number of searches, and the time it took. `ends_at` is the time at which the old engine ends.
fn followed(
    ends_at: Option<u64>,
    code: &str,
    marker: Option<QuitMarker>,
    next: Option<ServiceRuntime>,
    status: Option<&str>,
) -> (FollowState, usize, Duration) {
    run_paused(async {
        let (start, finds) = (Instant::now(), Cell::new(0));
        let find = || -> BoxFuture<'_, _> {
            finds.set(finds.get() + 1);
            Box::pin(ready(next.clone()))
        };
        let status = |_: ServiceRuntime| -> BoxFuture<'_, Option<Lossless>> {
            Box::pin(ready(status.map(|text| js::parse_lossless(text).unwrap())))
        };
        let pid_error = |pid| {
            assert_eq!(pid, 10);
            let has_ended = ends_at.is_some_and(|ms| start.elapsed() >= Duration::from_millis(ms));
            if has_ended { Some("ESRCH".to_owned()) } else { Some(code.to_owned()).filter(|code| !code.is_empty()) }
        };
        let tools = FollowTools {
            find: &find,
            marker: &|| marker.clone(),
            status: &status,
            pid_error: &pid_error,
            version: "1.10.0",
            root: "/example/asb",
        };
        let old = OldEngine { pid: 10, token: old_engine().source_token };
        (follow_engine(&old, tools).await, finds.get(), start.elapsed())
    })
}

const OWN_STATUS: Option<&str> = Some(r#"{"appVersion":"1.10.0","rootDir":"/example/asb/"}"#);

#[test]
fn follow_mode_says_alive_while_the_old_engine_pid_runs_for_5_s() {
    for code in ["", "EPERM"] {
        let marker = Some(marker_of(&old_engine().source_token));
        let (state, finds, lasted) = followed(None, code, marker, Some(new_engine()), OWN_STATUS);
        assert_eq!((state, finds, lasted), (FollowState::Alive, 0, Duration::from_secs(5)));
    }
}

#[test]
fn follow_mode_follows_the_new_engine_after_the_old_pid_ends_and_ignores_the_quit_marker_of_another_engine() {
    for ends_at in [0, 300] {
        let marker = Some(marker_of(&new_engine().source_token));
        let (state, finds, lasted) = followed(Some(ends_at), "", marker, Some(new_engine()), OWN_STATUS);
        assert_eq!((state, finds, lasted), (FollowState::Moved(new_engine()), 1, Duration::from_millis(ends_at)));
    }
}

#[test]
fn follow_mode_says_quit_for_the_quit_marker_of_an_engine_whose_old_pid_ends_300_ms_after_its_stream() {
    let marker = Some(marker_of(&old_engine().source_token));
    let (state, finds, _) = followed(Some(300), "", marker, Some(new_engine()), OWN_STATUS);
    assert_eq!((state, finds), (FollowState::Quit, 0));
}

#[test]
fn follow_mode_says_quit_for_another_version_another_root_no_root_and_a_failed_status_read() {
    for status in [
        Some(r#"{"appVersion":"2.0.0","rootDir":"/example/asb"}"#),
        Some(r#"{"appVersion":"1.10.0","rootDir":"/another/asb"}"#),
        Some(r#"{"appVersion":"1.10.0"}"#),
        Some("null"),
        None,
    ] {
        assert_eq!(followed(Some(0), "", None, Some(new_engine()), status).0, FollowState::Quit, "{status:?}");
    }
}

#[test]
fn follow_mode_says_quit_after_20_seconds_with_no_engine() {
    // The record of the old engine is no new engine.
    for next in [None, Some(old_engine())] {
        let (state, finds, lasted) = followed(Some(0), "", None, next, OWN_STATUS);
        assert_eq!((state, finds, lasted), (FollowState::Quit, 41, Duration::from_secs(20)));
    }
}

#[test]
fn the_follow_command_takes_only_one_line_with_a_pid_and_a_token() {
    let long = |size: usize| format!("{{\"pid\":10,\"token\":\"{}\"}}", "t".repeat(size - 21));
    for input in [
        "",
        "\n",
        "not json\n",
        "[]\n",
        "null\n",
        "{\"pid\":10}\n",
        "{\"token\":\"t\"}\n",
        "{\"pid\":0,\"token\":\"t\"}\n",
        "{\"pid\":-1,\"token\":\"t\"}\n",
        "{\"pid\":1.5,\"token\":\"t\"}\n",
        "{\"pid\":\"10\",\"token\":\"t\"}\n",
        "{\"pid\":2147483648,\"token\":\"t\"}\n",
        "{\"pid\":10,\"token\":\"\"}\n",
        "{\"pid\":10,\"token\":5}\n",
        "\n{\"pid\":10,\"token\":\"t\"}\n",
        &(long(5000) + "\n"),
        &(long(4097) + "\n"),
        &long(4097),
    ] {
        assert_eq!(read_old_engine(input.as_bytes()), None, "{}", &input[..input.len().min(30)]);
    }
    let old = |pid, token: &str| Some(OldEngine { pid, token: token.into() });
    assert_eq!(read_old_engine(&b"{\"pid\":10,\"token\":\"t\"}"[..]), old(10, "t"));
    assert_eq!(read_old_engine(&b"{\"token\":\"t\",\"pid\":2147483647,\"x\":1}\nrest"[..]), old(2_147_483_647, "t"));
    assert_eq!(read_old_engine((long(4096) + "\n").as_bytes()), old(10, &"t".repeat(4075)));
}
