//! A made-up home folder with hook records and a made-up `/proc`, and a made-up kitty that keeps its calls.

use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use asb_core::agy::records::{AgyRecord, agy_record};
use asb_core::agy::request::{AnswerItem, Approval, DisplayItem, Question};
use asb_core::agy::screen::KittyTools;
use asb_core::js::Units;
use asb_core::process::RunError;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::at;

pub struct Place {
    pub home: TempDir,
    /// The folder of the hook records.
    pub records: String,
    pub proc: String,
}

impl Place {
    /// `processes` are the PID, the command name, and the parent.
    pub fn new(processes: &[(u32, &str, u32)]) -> Self {
        let home = TempDir::new().unwrap();
        let (records, proc) = (at(&home, "records"), at(&home, "proc"));
        fs::create_dir(&records).unwrap();
        for (pid, comm, parent) in processes {
            fs::create_dir_all(at(&proc, &pid.to_string())).unwrap();
            let stat = format!("{pid} ({comm}) S {parent} {} 1 0 0\n", ["0"; 17].join(" "));
            fs::write(at(&proc, &format!("{pid}/stat")), stat).unwrap();
        }
        Self { home, records, proc }
    }

    pub fn home(&self) -> String {
        at(&self.home, "")
    }

    /// Writes `<id>.json`: `record` with the changes, where `null` removes a key.
    pub fn put(&self, id: &str, mut record: Value, changes: Value) {
        let fields = record.as_object_mut().unwrap();
        fields.extend(changes.as_object().unwrap().clone());
        fields.retain(|_, value| !value.is_null());
        self.write(&format!("{id}.json"), &record.to_string());
    }

    /// Writes a private file next to the records.
    pub fn write(&self, name: &str, text: &str) {
        write_private(at(&self.records, name), text);
    }
}

pub fn write_private(file: impl AsRef<Path>, text: &str) {
    fs::write(&file, text).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
}

/// The start ticks of the made-up live processes.
pub fn start_of(pid: u32) -> Option<String> {
    match pid {
        400 => Some("4377321".to_owned()),
        500 => Some("88".to_owned()),
        _ => None,
    }
}

/// A record that the check of the reader accepts.
pub fn record_of(value: &Value) -> AgyRecord {
    agy_record(value, value["conversationId"].as_str().unwrap(), "/home/u").unwrap()
}

/// The calls of a made-up kitty: the arguments of each one, and `<text>` for a text on stdin.
#[derive(Default)]
pub struct Calls(Mutex<Vec<Vec<String>>>);

impl Calls {
    pub fn add(&self, args: &[&str], input: Option<&str>) {
        let input = input.map(|input| format!("<{input}>"));
        self.0.lock().unwrap().push(args.iter().map(|arg| (*arg).to_owned()).chain(input).collect());
    }

    pub fn take(&self) -> Vec<Vec<String>> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// The tools with this kitty: `screen` gives the text of each screen read, and `key` gets each other call.
pub fn kitty_tools<'a>(
    home: &str,
    proc_dir: &str,
    calls: &'a Calls,
    screen: impl Fn() -> Result<String, RunError> + Send + Sync + 'a,
    key: impl Fn(&[&str], Option<&str>) -> Result<(), RunError> + Send + Sync + 'a,
) -> KittyTools<'a> {
    KittyTools {
        home: home.to_owned(),
        proc_dir: proc_dir.to_owned(),
        start_of: Box::new(start_of),
        exec: Box::new(move |args, input| {
            calls.add(args, input);
            if args[3] == "get-text" { screen() } else { key(args, input).map(|()| String::new()) }
        }),
        wait: Box::new(|_: Duration| {}),
    }
}

/// The actions of the calls (`get-text`, `send-text`, `send-key`).
pub fn actions(calls: &[Vec<String>]) -> Vec<&str> {
    calls.iter().map(|args| args[3].as_str()).collect()
}

/// The calls that are no screen read, without the window: the action and its arguments.
pub fn keys(calls: &[Vec<String>]) -> Vec<String> {
    let is_shown = |arg: &&String| !arg.starts_with("--match") && !arg.starts_with("id:");
    let line = |args: &Vec<String>| args[3..].iter().filter(is_shown).cloned().collect::<Vec<_>>().join(" ");
    calls.iter().filter(|args| args[3] != "get-text").map(line).collect()
}

pub fn question(text: &str, labels: &[&str], multi_select: bool) -> Question {
    let options = labels.iter().map(|label| Units::from(*label)).collect();
    Question { question: Units::from(text), options, multi_select }
}

pub fn selected(labels: &[&str]) -> AnswerItem {
    AnswerItem { selected: labels.iter().map(|label| Units::from(*label)).collect(), other: None }
}

pub fn other(text: &str) -> AnswerItem {
    AnswerItem { selected: Vec::new(), other: Some(Units::from(text)) }
}

pub fn display(label: &str, text: &str) -> DisplayItem {
    DisplayItem { label: label.to_owned(), text: Units::from(text) }
}

pub fn approval(title: &str, items: &[(&str, &str)]) -> Approval {
    Approval { title: title.to_owned(), display: items.iter().map(|(label, text)| display(label, text)).collect() }
}

/// The hook record of a live agy or mcode in kitty 300.
pub fn live_record(id: &str) -> Value {
    json!({
        "conversationId": id, "workspace": if cfg!(windows) { "C:\\work\\demo" } else { "/work/demo" }, "state": "done", "stateAtMs": 1,
        "createdAtMs": 1, "event": "Stop", "agyPid": 400, "agyStartTicks": "4377321", "kittyWindowId": "2", "kittyPid": "300",
        "kittyListenOn": "unix:@kitty-300",
    })
}
