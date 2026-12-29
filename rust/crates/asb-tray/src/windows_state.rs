//! What the Windows tray decides, with no call of Windows (port of `scripts/asb-tray.ps1`): the order of its steps, its texts, and its limits.
//! `windows.rs` carries it out.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::io;
use std::process::Command;
use std::time::Duration;

use asb_core::js;
use asb_core::linux_system::package_program;
use asb_core::platform::Platform;
use serde_json::Value;

pub mod request;

pub const TITLE: &str = "ASB";
pub const NO_WINDOW: &str = "ASB has no window on this PC. Run asb doctor.";
/// The launcher found no way to open the board (see `asb doctor`).
pub const NO_WINDOW_CODE: i32 = 3;
/// The launcher ends about 30 s after the board opens; the exit code 3 comes before that.
pub const LAUNCHER_WAIT: Duration = Duration::from_secs(30);

const CANNOT_OPEN: &str = "ASB cannot open its window.";
const NO_PAIRING_LINK: &str = "ASB cannot make a pairing link.";
const REPEATED_FAILURES: &str = "ASB stopped after repeated failures.";
const MOST_FAILURES: usize = 5;
/// 10 minutes in the ticks of `System::local_time`
const FAILURE_TICKS: i64 = 10 * 60 * 10_000_000;
const SHORT: Duration = Duration::from_secs(5);
const LONG: Duration = Duration::from_secs(10);

/// What the program does: `asb-tray.exe [-Open | --probe]`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Tray,
    /// The Start menu link: only the launcher runs, which starts the engine when none runs.
    Open,
    /// For `asb_core::linux_system::board_check`
    Probe,
}

impl Start {
    /// PowerShell takes its parameter names in any case. Another argument has no effect, as the path of Node.js in the Run value of 1.26.0.
    pub fn of_arguments(arguments: impl IntoIterator<Item = OsString>) -> Self {
        let mut start = Self::Tray;
        for argument in arguments {
            if argument == "--probe" {
                return Self::Probe;
            }
            if argument.eq_ignore_ascii_case("-Open") {
                start = Self::Open;
            }
        }
        start
    }
}

/// A program that the tray starts, always `asb`: only `asb` finds the GTK of the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Program {
    Engine,
    /// It opens the board, and with a kind also the Messages or Usage window.
    Launcher(Option<&'static str>),
}

impl Program {
    /// `root` is the folder of the ASB package.
    pub fn command(self, root: &str) -> Command {
        let mut command = Command::new(package_program(root, "asb", Platform::Windows));
        match self {
            Self::Engine => {
                command.args(["engine", "run"]).env("ASB_ENGINE_LOG", "1");
            }
            Self::Launcher(Some(window)) => {
                command.env("ASB_OPEN_WINDOW", window);
            }
            // As in 1.26.0, an ASB_OPEN_WINDOW of the tray itself stays.
            Self::Launcher(None) => {}
        }
        command
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Warning,
    Error,
}

/// An entry of the menu
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Show(&'static str),
    CopyPairingLink,
    Quit,
}

/// The menu; `None` is the separator.
pub const MENU: [Option<(&str, Item)>; 6] = [
    Some(("Open ASB", Item::Show("board"))),
    Some(("Messages", Item::Show("messages"))),
    Some(("Usage", Item::Show("usage"))),
    None,
    Some(("Copy phone pairing link", Item::CopyPairingLink)),
    Some(("Quit ASB", Item::Quit)),
];

/// The calls of the tray. A process has a number of its own, because Windows gives a PID again.
pub trait System {
    /// The clock of the PC in its time zone, in units of 100 ns
    fn local_time(&self) -> i64;
    /// A POST to the engine. The value of a reply that is no JSON is its text. The error is the body of a refusal, else empty.
    fn post(&self, route: &str, body: &str) -> Result<Value, String>;
    fn start(&self, program: Program) -> io::Result<u32>;
    /// `Tray::ended` gets the process after its end, also when it ended before this call.
    fn watch(&self, process: u32) -> io::Result<()>;
    /// The exit code, one time; `None` for a process that runs.
    fn exit_code(&self, process: u32) -> Option<i32>;
    /// Waits for the end of the process, and kills it after the limit.
    fn end(&self, process: u32, limit: Duration);
    /// Text for the clipboard; `None` clears it. False when Windows refuses it.
    fn set_clipboard(&self, text: Option<&str>) -> bool;
    fn show_balloon(&self, text: &str, icon: Icon, time: Duration);
    fn show_menu(&self);
    /// `Tray::stop` comes after this time.
    fn stop_later(&self, time: Duration);
    /// Takes the icon away and ends the message loop.
    fn stop(&self);
}

/// The mouse messages of a notification icon
mod mouse {
    pub const LEFT_UP: u32 = 0x202;
    pub const LEFT_DOUBLE: u32 = 0x203;
    pub const RIGHT_UP: u32 = 0x205;
    pub const RIGHT_DOUBLE: u32 = 0x206;
    pub const MIDDLE_UP: u32 = 0x208;
    pub const MIDDLE_DOUBLE: u32 = 0x209;
}

/// Each method takes `&self` and holds no borrow during a call of the system, because Windows can send a message in the middle of one.
pub struct Tray<S> {
    pub system: S,
    engine: Cell<u32>,
    launcher: Cell<Option<u32>>,
    /// The local times of the engine failures
    failures: RefCell<Vec<i64>>,
    is_quitting: Cell<bool>,
    is_double_click: Cell<bool>,
}

impl<S: System> Tray<S> {
    /// The engine starts first, also when one runs already. After an error of a later step, it runs on with no tray.
    pub fn start(system: S) -> io::Result<Self> {
        let engine = Cell::new(system.start(Program::Engine)?);
        Ok(Self {
            system,
            engine,
            launcher: Cell::default(),
            failures: RefCell::default(),
            is_quitting: Cell::default(),
            is_double_click: Cell::default(),
        })
    }

    pub fn watch_engine(&self) -> io::Result<()> {
        self.system.watch(self.engine.get())
    }

    /// The exit event of a process
    pub fn ended(&self, process: u32) {
        let is_engine = process == self.engine.get();
        if !is_engine && self.launcher.get() != Some(process) {
            return;
        }
        match self.system.exit_code(process) {
            Some(code) if is_engine => self.engine_ended(code),
            Some(code) => self.launcher_ended(code),
            None => {}
        }
    }

    fn launcher_ended(&self, code: i32) {
        self.launcher.set(None);
        if code == NO_WINDOW_CODE {
            self.system.show_balloon(NO_WINDOW, Icon::Warning, LONG);
        }
    }

    /// A stop (exit code 0) ends the tray too; a crash starts the engine again, at most 5 times in 10 minutes.
    fn engine_ended(&self, code: i32) {
        if self.is_quitting.get() {
            return;
        }
        if code == 0 {
            return self.system.stop();
        }
        let now = self.system.local_time();
        let count = {
            let mut failures = self.failures.borrow_mut();
            failures.retain(|failure| now - failure < FAILURE_TICKS);
            failures.push(now);
            failures.len()
        };
        if count > MOST_FAILURES {
            self.is_quitting.set(true);
            self.system.show_balloon(REPEATED_FAILURES, Icon::Error, LONG);
            return self.system.stop_later(LONG);
        }
        // As in 1.26.0, the icon stays when the engine does not start or cannot be watched.
        if let Ok(engine) = self.system.start(Program::Engine) {
            self.engine.set(engine);
            let _ = self.watch_engine();
        }
    }

    /// The end of the time of `System::stop_later`
    pub fn stop(&self) {
        self.system.stop();
    }

    /// A mouse message of the icon. As in .NET, the second click of a double click is none.
    pub fn mouse(&self, message: u32) {
        match message {
            mouse::LEFT_DOUBLE | mouse::RIGHT_DOUBLE | mouse::MIDDLE_DOUBLE => self.is_double_click.set(true),
            mouse::LEFT_UP | mouse::RIGHT_UP | mouse::MIDDLE_UP => {
                let is_second = self.is_double_click.take();
                match message {
                    mouse::RIGHT_UP => self.system.show_menu(),
                    mouse::LEFT_UP if !is_second => self.select(Item::Show("board")),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    pub fn select(&self, item: Item) {
        match item {
            Item::Show(window) => self.show_window(window),
            Item::CopyPairingLink => self.copy_pairing_link(),
            Item::Quit => self.quit(),
        }
    }

    /// An open board shows the window itself; without one, a new board opens with it.
    fn show_window(&self, window: &'static str) {
        let reply = self.system.post("/api/engine/show-window", &format!(r#"{{"window":"{window}"}}"#));
        if reply.is_ok_and(|reply| is_true(&member(&reply, "shown"))) {
            return;
        }
        if let Some(launcher) = self.launcher.get() {
            // A board that starts now reports soon.
            let Some(code) = self.system.exit_code(launcher) else { return };
            self.launcher_ended(code);
        }
        let launcher = self.system.start(Program::Launcher(Some(window).filter(|window| *window != "board")));
        let is_watched = launcher.and_then(|launcher| {
            self.launcher.set(Some(launcher));
            self.system.watch(launcher)
        });
        if is_watched.is_err() {
            self.system.show_balloon(CANNOT_OPEN, Icon::Warning, SHORT);
        }
    }

    fn copy_pairing_link(&self) {
        let text = match self.system.post("/api/phone/pairing", "{}") {
            Ok(reply) => {
                // `Set-Clipboard` clears the clipboard for no value, takes a list as lines, and refuses an empty text.
                let link = match member(&reply, "uri") {
                    Value::Null => None,
                    Value::Array(lines) if lines.is_empty() => None,
                    Value::Array(lines) => Some(lines.iter().map(text_of).collect::<Vec<_>>().join("\r\n")),
                    link => Some(text_of(&link)),
                };
                if link.as_deref() != Some("") && self.system.set_clipboard(link.as_deref()) {
                    return;
                }
                NO_PAIRING_LINK.into()
            }
            Err(body) => {
                let error = member(&js::parse(&body).unwrap_or_default(), "error");
                if is_truthy(&error) { text_of(&error) } else { NO_PAIRING_LINK.into() }
            }
        };
        // `ShowBalloonTip` refuses an empty text, which an empty object gives.
        if !text.is_empty() {
            self.system.show_balloon(&text, Icon::Warning, SHORT);
        }
    }

    fn quit(&self) {
        self.is_quitting.set(true);
        let _ = self.system.post("/api/engine/stop", "{}");
        self.system.end(self.engine.get(), LONG);
        self.system.stop();
    }
}

/// `$value.name`: PowerShell takes a name in any case, reads it through a list, and gives null for a name that is not there.
fn member(value: &Value, name: &str) -> Value {
    match value {
        Value::Object(object) => {
            let found = object.iter().find(|(key, _)| key.eq_ignore_ascii_case(name));
            found.map_or(Value::Null, |(_, value)| value.clone())
        }
        Value::Array(entries) => {
            let mut found = members(entries, name);
            if found.len() > 1 { Value::Array(found) } else { found.pop().unwrap_or_default() }
        }
        _ => Value::Null,
    }
}

/// The values of all objects in the list, also in its inner lists. A value that is a list gives its entries.
fn members(entries: &[Value], name: &str) -> Vec<Value> {
    let mut found = Vec::new();
    for entry in entries {
        match entry {
            Value::Array(entries) => found.extend(members(entries, name)),
            entry if js::is_object(entry) => match member(entry, name) {
                Value::Array(values) => found.extend(values),
                value => found.push(value),
            },
            _ => {}
        }
    }
    found
}

/// `[string]$value`
fn text_of(value: &Value) -> String {
    match value {
        Value::Array(entries) => entries.iter().map(inner_text).collect::<Vec<_>>().join(" "),
        Value::Object(object) if js::is_object(value) && !object.is_empty() => {
            let entries: Vec<_> = object.iter().map(|(name, value)| format!("{name}={}", inner_text(value))).collect();
            format!("@{{{}}}", entries.join("; "))
        }
        _ => inner_text(value).into(),
    }
}

/// The text of a value in a list or an object: PowerShell shows no content of a further list or object there.
// shortcut: a number has its JavaScript text, which differs with an exponent or more than 15 digits (`1E+15`); upgrade if the engine sends one.
fn inner_text(value: &Value) -> Cow<'_, str> {
    match value {
        Value::Null => "".into(),
        Value::Bool(value) => if *value { "True" } else { "False" }.into(),
        Value::Array(_) => "System.Object[]".into(),
        value if js::is_object(value) => "".into(),
        value => js::string_of(value),
    }
}

/// `if ($value)`: a list with one entry counts as its entry.
fn is_truthy(value: &Value) -> bool {
    match value.as_array().map(Vec::as_slice) {
        Some([]) => false,
        Some([Value::Array(entries)]) => !entries.is_empty(),
        Some([entry]) => js::truthy(entry),
        _ => js::truthy(value),
    }
}

/// `$value -eq $true`: PowerShell changes the right side to the type of the left side. For a list, one equal entry is enough.
fn is_true(value: &Value) -> bool {
    match value {
        Value::String(text) => text.eq_ignore_ascii_case("true"),
        Value::Array(entries) => entries.iter().any(|entry| !entry.is_array() && is_true(entry)),
        _ => *value == Value::Bool(true) || value.as_f64() == Some(1.0),
    }
}
