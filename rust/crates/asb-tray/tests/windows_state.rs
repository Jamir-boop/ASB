//! The Windows tray with a made-up system. Also the tests of
//! `test/asb-windows.test.mjs` and `test/asb-win32-files.test.mjs` that name the tray and its files.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};

use asb_core::js;
use asb_tray::windows_state::request::{post, post_with_limit, result_of};
use asb_tray::windows_state::{Icon, Item, LAUNCHER_WAIT, MENU, NO_WINDOW, Program, Start, System, TITLE, Tray};
use serde_json::{Value, json};

const LEFT_UP: u32 = 0x202;
const LEFT_DOUBLE: u32 = 0x203;
const RIGHT_UP: u32 = 0x205;

fn package_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").join(name)
}

#[derive(Default)]
struct FakeProcess {
    code: Option<i32>,
    is_watched: bool,
}

#[derive(Default)]
struct Fake {
    log: RefCell<Vec<String>>,
    processes: RefCell<Vec<FakeProcess>>,
    ended: RefCell<VecDeque<u32>>,
    start_fails: Cell<bool>,
    clipboard_fails: Cell<bool>,
    engine_stays: Cell<bool>,
    ticks: Cell<i64>,
    /// The status 0 is no reply.
    reply: RefCell<(u16, String)>,
}

impl Fake {
    fn add(&self, line: String) {
        self.log.borrow_mut().push(line);
    }

    fn process_ends(&self, back: usize, code: i32) {
        let mut processes = self.processes.borrow_mut();
        let Some(place) = processes.len().checked_sub(back + 1) else { return };
        let process = &mut processes[place];
        if process.code.is_none() {
            process.code = Some(code);
            if process.is_watched {
                self.ended.borrow_mut().push_back(place as u32 + 1);
            }
        }
    }
}

impl System for Fake {
    fn local_time(&self) -> i64 {
        self.ticks.get()
    }

    fn post(&self, route: &str, body: &str) -> Result<Value, String> {
        self.add(format!("post {route} {body}"));
        match &*self.reply.borrow() {
            (0, _) => Err(String::new()),
            (status, text) => result_of(*status, text.clone()),
        }
    }

    fn start(&self, program: Program) -> io::Result<u32> {
        self.add(match program {
            Program::Engine => "start engine".into(),
            Program::Launcher(window) => format!("start launcher {}", window.unwrap_or_default()).trim_end().into(),
        });
        if self.start_fails.get() {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.processes.borrow_mut().push(FakeProcess::default());
        Ok(self.processes.borrow().len() as u32)
    }

    fn watch(&self, process: u32) -> io::Result<()> {
        self.add(format!("watch {process}"));
        self.processes.borrow_mut()[process as usize - 1].is_watched = true;
        Ok(())
    }

    fn exit_code(&self, process: u32) -> Option<i32> {
        self.processes.borrow()[process as usize - 1].code
    }

    fn end(&self, process: u32, limit: Duration) {
        self.add(format!("wait {process} {}", limit.as_millis()));
        if self.engine_stays.get() && self.exit_code(process).is_none() {
            self.add(format!("kill {process}"));
        }
    }

    fn set_clipboard(&self, text: Option<&str>) -> bool {
        self.add(text.map_or("clear clipboard".into(), |text| format!("clipboard {text}")));
        !self.clipboard_fails.get()
    }

    fn show_balloon(&self, text: &str, icon: Icon, time: Duration) {
        self.add(format!("balloon {} ASB {icon:?} {text}", time.as_millis()));
    }

    fn show_menu(&self) {}

    fn stop_later(&self, time: Duration) {
        self.add(format!("stop later {}", time.as_millis()));
    }

    fn stop(&self) {
        self.log.borrow_mut().extend(["hide".into(), "stop".into()]);
    }
}

/// A tray with a running engine, which is process 1. Its log is empty.
fn started() -> Tray<Fake> {
    let tray = Tray::start(Fake::default()).unwrap();
    tray.watch_engine().unwrap();
    assert_eq!(steps(&tray), ["start engine", "watch 1"]);
    tray
}

fn steps(tray: &Tray<Fake>) -> Vec<String> {
    tray.system.log.take()
}

/// The newest process ends, and the tray gets its event.
fn newest_ends(tray: &Tray<Fake>, code: i32) {
    tray.system.process_ends(0, code);
    let process = tray.system.ended.borrow_mut().pop_front();
    tray.ended(process.unwrap());
}

fn item(label: &str) -> Item {
    MENU.iter().flatten().find(|(text, _)| *text == label).unwrap().1
}

#[test]
fn a_crash_starts_the_engine_again_at_most_5_times_in_10_minutes() {
    let tray = started();
    // The first failure is 10 minutes old at the last one, so it does not count.
    for process in 2..=7 {
        newest_ends(&tray, 1);
        assert_eq!(steps(&tray), ["start engine".to_owned(), format!("watch {process}")]);
        if process == 2 {
            tray.system.ticks.set(10 * 60 * 10_000_000);
        }
    }
    newest_ends(&tray, -1_073_741_819);
    let stopped = "balloon 10000 ASB Error ASB stopped after repeated failures.";
    assert_eq!(steps(&tray), [stopped, "stop later 10000"]);
    // A stop of the engine ends the tray.
    let tray = started();
    newest_ends(&tray, 0);
    assert_eq!(steps(&tray), ["hide", "stop"]);
}

#[test]
fn quit_ends_the_engine_and_then_the_tray() {
    for (stays, end) in [(false, &["hide", "stop"][..]), (true, &["kill 1", "hide", "stop"])] {
        let tray = started();
        tray.system.engine_stays.set(stays);
        tray.select(item("Quit ASB"));
        assert_eq!(steps(&tray), [&["post /api/engine/stop {}", "wait 1 10000"], end].concat());
        // Its end is no crash now.
        newest_ends(&tray, 1);
        assert!(steps(&tray).is_empty());
    }
}

#[test]
fn a_click_starts_one_board_when_none_shows_the_window() {
    let tray = started();
    let post = "post /api/engine/show-window {\"window\":\"messages\"}";
    tray.system.reply.replace((200, "{\"shown\":true}".into()));
    tray.select(item("Messages"));
    assert_eq!(steps(&tray), [post]);
    tray.system.reply.replace((200, "{\"shown\":false}".into()));
    tray.select(item("Messages"));
    assert_eq!(steps(&tray), [post, "start launcher messages", "watch 2"]);
    // The board of the first click starts now.
    tray.select(item("Messages"));
    assert_eq!(steps(&tray), [post]);
    newest_ends(&tray, 0);
    tray.select(item("Open ASB"));
    let board = "post /api/engine/show-window {\"window\":\"board\"}";
    assert_eq!(steps(&tray), [board, "start launcher", "watch 3"]);
    newest_ends(&tray, 0);
    tray.system.start_fails.set(true);
    tray.select(item("Open ASB"));
    let failed = "balloon 5000 ASB Warning ASB cannot open its window.";
    assert_eq!(steps(&tray), [board, "start launcher", failed]);
}

#[test]
fn the_pairing_link_goes_to_the_clipboard_or_a_balloon_says_why_not() {
    let tray = started();
    let no_link = "balloon 5000 ASB Warning ASB cannot make a pairing link.";
    for (status, reply, clipboard_fails, expected) in [
        (200, r#"{"uri":"asb://a"}"#, false, &["clipboard asb://a"][..]),
        (200, r#"{"uri":"asb://a"}"#, true, &["clipboard asb://a", no_link]),
        (409, r#"{"error":"Turn on phone access."}"#, false, &["balloon 5000 ASB Warning Turn on phone access."]),
        (0, "", false, &[no_link]),
    ] {
        tray.system.reply.replace((status, reply.into()));
        tray.system.clipboard_fails.set(clipboard_fails);
        tray.select(item("Copy phone pairing link"));
        assert_eq!(steps(&tray), [&["post /api/phone/pairing {}"], expected].concat(), "{status} {reply}");
    }
}

#[test]
fn an_engine_that_does_not_start_gives_no_tray() {
    assert!(Tray::start(Fake { start_fails: true.into(), ..Fake::default() }).is_err());
}

/// The rule of `NotifyIcon` in .NET: a double click gives one click.
#[test]
fn only_the_first_click_of_a_double_click_opens_the_board() {
    let tray = Tray::start(Fake::default()).unwrap();
    let clicks = |messages: &[u32]| {
        tray.system.log.take();
        messages.iter().for_each(|message| tray.mouse(*message));
        tray.system.log.borrow().iter().filter(|line| line.starts_with("post")).count()
    };
    for (messages, count) in [
        (&[0x200, 0x201, LEFT_UP][..], 1),
        (&[0x201, LEFT_UP, LEFT_DOUBLE, LEFT_UP], 1),
        (&[0x201, LEFT_UP, LEFT_DOUBLE, LEFT_UP, 0x201, LEFT_UP], 2),
        (&[0x204, RIGHT_UP, 0x206, RIGHT_UP, 0x207, 0x208, 0x209, 0x208], 0),
        (&[0x206, RIGHT_UP, LEFT_UP], 1),
    ] {
        assert_eq!(clicks(messages), count, "{messages:x?}");
    }
}

#[test]
fn the_tray_starts_asb_with_the_environment_of_1_26_0() {
    let root = "C:\\Program Files\\asb";
    for (program, arguments, variable) in [
        (Program::Engine, &["engine", "run"][..], Some(("ASB_ENGINE_LOG", "1"))),
        (Program::Launcher(None), &[], None),
        (Program::Launcher(Some("usage")), &[], Some(("ASB_OPEN_WINDOW", "usage"))),
    ] {
        let command = program.command(root);
        assert_eq!(command.get_program(), "C:\\Program Files\\asb\\bin\\asb.exe");
        assert!(command.get_args().eq(arguments.iter().copied()));
        let changes: Vec<_> = command
            .get_envs()
            .map(|(name, value)| (name.to_str().unwrap(), value.unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(changes, Vec::from_iter(variable));
    }
}

/// `the tray script assigns no value to its switch parameter` and
/// `the -Open branch waits 30 s for the launcher and shows the text of the tray balloon in a message box on exit code 3`
#[test]
fn the_switch_open_only_starts_the_launcher() {
    let start = |arguments: &[&str]| Start::of_arguments(arguments.iter().map(Into::into));
    for (arguments, expected) in [
        (&[][..], Start::Tray),
        (&["C:\\Program Files\\nodejs\\node.exe"], Start::Tray),
        (&["-Open"], Start::Open),
        (&["-open"], Start::Open),
        (&["C:\\node.exe", "-Open"], Start::Open),
        (&["--probe"], Start::Probe),
    ] {
        assert_eq!(start(arguments), expected, "{arguments:?}");
    }
    assert_eq!((LAUNCHER_WAIT.as_millis(), NO_WINDOW), (30_000, "ASB has no window on this PC. Run asb doctor."));
    let tray = Tray::start(Fake::default()).unwrap();
    tray.select(Item::Show("board"));
    tray.system.process_ends(0, 3);
    tray.ended(2);
    assert_eq!(*tray.system.log.borrow().last().unwrap(), format!("balloon 10000 ASB Warning {NO_WINDOW}"));
    let text = |name: &str| std::fs::read_to_string(package_file(name)).unwrap().replace("\r\n", "\n");
    let script = text("scripts/asb-tray.ps1");
    assert!(script.contains("\nparam([string]$Node = '', [switch]$Open)\n"));
    assert_eq!(script.matches("[switch]").count(), 1);
    // PowerShell takes the names of its variables in any case.
    for after in script.to_lowercase().split("$open").skip(1) {
        assert!(!after.trim_start().starts_with('='), "{after}");
    }
    let last =
        "\nif ($Open) { Start-Process -FilePath $tray -ArgumentList '-Open' } else { Start-Process -FilePath $tray }";
    assert!(script.trim_end().ends_with(last) && !script.contains("exit"));
    // Only Windows has the message box. `tests/windows/check-tray.ps1` looks at the real one.
    let program = text("rust/crates/asb-tray/src/windows.rs");
    let open = program.split_once("\nfn open() ").unwrap().1.split_once("\n}\n").unwrap().0;
    let message_box = "MessageBoxW(null_mut(), wide(NO_WINDOW).as_ptr(), wide(TITLE).as_ptr(), MB_OK | MB_ICONWARNING)";
    assert!(open.contains(message_box) && open.ends_with("\n    Ok(0)"), "{open}");
    assert_eq!(TITLE, "ASB");
}

#[test]
fn the_windows_tray_icon_is_a_32_x_32_rgba_png() {
    let bytes = std::fs::read(package_file("assets/icons/asb-tray-32.png")).unwrap();
    assert_eq!(bytes[..8], *b"\x89PNG\r\n\x1a\n");
    assert_eq!(bytes[12..26], *b"IHDR\0\0\0\x20\0\0\0\x20\x08\x06");
}

#[test]
fn the_start_menu_link_icon_is_one_ico_file_with_png_images_at_16_32_48_and_256_px() {
    let bytes = std::fs::read(package_file("assets/icons/asb.ico")).unwrap();
    assert_eq!(bytes[..6], [0, 0, 1, 0, 4, 0]);
    let number = |place: usize| u32::from_le_bytes(bytes[place..place + 4].try_into().unwrap()) as usize;
    for (entry, size) in [16u32, 32, 48, 256].into_iter().enumerate() {
        let entry = 6 + 16 * entry;
        let (length, offset) = (number(entry + 8), number(entry + 12));
        let png = &bytes[offset..offset + length];
        // The entry has 0 for 256.
        assert_eq!(bytes[entry..entry + 8], [size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        assert_eq!(png[..8], *b"\x89PNG\r\n\x1a\n");
        assert_eq!(png[12..26], [b"IHDR", &size.to_be_bytes()[..], &size.to_be_bytes(), &[8, 6]].concat());
    }
}

/// An engine for one request: it gives this reply, and keeps the request.
fn engine(reply: &'static [u8], stays_open: bool) -> (u16, JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let answer = move || {
        let mut stream: TcpStream = listener.accept().unwrap().0;
        let (mut request, mut byte) = (Vec::new(), [0]);
        while !request.ends_with(b"{}") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        stream.write_all(reply).unwrap();
        if stays_open {
            // Until the tray closes the connection.
            let _ = stream.read(&mut byte);
        }
        request
    };
    (port, Builder::new().spawn(answer).unwrap())
}

#[test]
fn a_request_reads_the_runtime_file_each_time_and_has_the_headers_of_1_26_0() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("service.json");
    let failed = Err(String::new());
    assert_eq!(post(&file, "/x", "{}"), failed);
    let token = "ab".repeat(32);
    let ask = |reply, stays_open, limit| {
        let (port, engine) = engine(reply, stays_open);
        let runtime = json!({ "schema": 1, "pid": 1, "port": port, "sourceToken": token });
        std::fs::write(&file, js::stringify(&runtime)).unwrap();
        let result = post_with_limit(&file, "/api/phone/pairing", "{}", limit);
        (result, port, String::from_utf8(engine.join().unwrap()).unwrap())
    };
    let limit = Duration::from_secs(10);
    let (result, port, request) =
        ask(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"uri\":\"asb://\xc3\xa9\"}", false, limit);
    assert_eq!(result, Ok(json!({ "uri": "asb://\u{e9}" })));
    assert_eq!(
        request,
        format!(
            "POST /api/phone/pairing HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nX-ASB-Source-Token: {token}\r\nOrigin: http://127.0.0.1:{port}\r\n\
             Content-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
        )
    );
    for (reply, expected) in [
        (&b"HTTP/1.1 200 OK\r\n\r\nx"[..], Ok(json!("x"))),
        (b"HTTP/1.1 200 OK\r\n\r\n", Ok(json!(""))),
        (b"HTTP/1.1 409 Conflict\r\n\r\n{\"error\":\"a\"}", Err("{\"error\":\"a\"}".into())),
        (b"HTTP/1.1 500\r\n\r\n", failed.clone()),
        (b"HTTP/1.1 200 OK\r\n", failed.clone()),
        (b"no HTTP\r\n\r\n", failed.clone()),
        (b"", failed.clone()),
    ] {
        assert_eq!(ask(reply, false, limit).0, expected);
    }
    // The limit is for the complete reply.
    let start = Instant::now();
    assert_eq!(ask(b"HTTP/1.1 200 OK\r\n\r\n{", true, Duration::from_millis(100)).0, failed);
    assert!(start.elapsed() < limit);
    for runtime in [
        "{",
        "null",
        "{}",
        r#"{"port":0,"sourceToken":""}"#,
        r#"{"port":70000}"#,
        r#"{"port":1,"sourceToken":"a\r\nb: c"}"#,
    ] {
        std::fs::write(&file, runtime).unwrap();
        assert_eq!(post(&file, "/x", "{}"), failed, "{runtime}");
    }
}
