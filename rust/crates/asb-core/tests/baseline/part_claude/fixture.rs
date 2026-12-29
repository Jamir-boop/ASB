//! Shared parts of the Claude tests: made-up transcripts in the forms of the baseline tests, and a folder with one reader.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use asb_core::claude::desktop::{ClaudeReader, DEFAULT_MAX_JSONL_BYTES, DesktopLoad};
use asb_core::claude::registry::LiveRecord;
use asb_core::claude::signals::Signals;
use asb_core::js;
use asb_core::platform::Platform::{self, Linux};
use asb_core::positions_api::{PositionSection, PositionSource};
use asb_core::reader::{FileChange, FileScan, Loaded, ReaderSource, WatchState};
use asb_core::thread::Thread;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::part_claude_cli::cache::mark_folder_change;
use crate::support::at;

/// 2026-05-09T04:00:00.000Z. The offset of a record is in milliseconds after it.
pub const NOW: f64 = 1_778_299_200_000.0;
/// The transcript of the session `local_root`.
pub const ROOT: &str = "projects/project/cli_root.jsonl";
/// The tail limits of most tests: with the second one, each append goes to the kept lifecycle of a large transcript.
pub const LIMITS: [u64; 2] = [DEFAULT_MAX_JSONL_BYTES, 256];

/// What `lifecycle_running` is for a chat that is Working, Idle, or Unknown.
pub const WORKING: Option<bool> = Some(true);
pub const IDLE: Option<bool> = Some(false);
pub const UNKNOWN: Option<bool> = None;

pub fn ms(offset: i64) -> f64 {
    NOW + offset as f64
}

pub fn iso(offset: i64) -> String {
    js::to_iso_string(ms(offset)).unwrap()
}

/// `base` with the fields of `extra`.
pub fn with(mut base: Value, extra: Value) -> Value {
    let Value::Object(extra) = extra else { panic!("{extra}") };
    base.as_object_mut().unwrap().extend(extra);
    base
}

/// A live registry record with no fields.
pub fn live_record() -> LiveRecord {
    LiveRecord {
        pid: 0,
        proc_start: String::new(),
        session_id: String::new(),
        host_session_id: None,
        name: "".into(),
        status: None,
        waiting_for: None,
        status_updated_at: 0.0,
        cwd: None,
        kind: None,
        entrypoint: None,
        started_at: 0.0,
        bridge_session_id: None,
        messaging_socket_path: None,
    }
}

/// The records as lines. A list in a list is a group of records.
pub fn jsonl(records: &Value) -> String {
    match records {
        Value::Array(records) => records.iter().map(jsonl).collect(),
        record => format!("{}\n", js::stringify(record)),
    }
}

pub fn event(kind: &str, offset: i64, extra: Value) -> Value {
    with(json!({ "type": kind, "timestamp": iso(offset) }), extra)
}

pub fn end(offset: i64) -> Value {
    event("assistant", offset, json!({ "message": { "stop_reason": "end_turn", "content": "Done." } }))
}

pub fn thinking(offset: i64) -> Value {
    event("assistant", offset, json!({ "message": { "content": [{ "type": "thinking" }] } }))
}

pub fn prompt(offset: i64) -> Value {
    event("user", offset, json!({ "message": { "content": "Continue this work." } }))
}

/// The first record of a resumed child in a real transcript: the message, as a meta record.
pub fn message(offset: i64) -> Value {
    with(prompt(offset), json!({ "isMeta": true, "isSidechain": true }))
}

/// A record with no lifecycle meaning.
pub fn padding(offset: i64, bytes: usize) -> Value {
    event("progress", offset, json!({ "data": "x".repeat(bytes) }))
}

pub fn call(offset: i64, id: &str, name: &str, input: Value) -> Value {
    let content = json!([{ "type": "tool_use", "id": id, "name": name, "input": input }]);
    event("assistant", offset, json!({ "message": { "stop_reason": "tool_use", "content": content } }))
}

/// A tool call with no stop reason.
pub fn open_call(offset: i64, id: &str, name: &str) -> Value {
    event("assistant", offset, json!({ "message": { "content": [{ "type": "tool_use", "id": id, "name": name }] } }))
}

pub fn work(offset: i64) -> Value {
    open_call(offset, &format!("work{offset}"), "Bash")
}

pub fn answer(offset: i64, id: &str) -> Value {
    let content = json!([{ "type": "tool_result", "tool_use_id": id, "content": "Yes." }]);
    event("user", offset, json!({ "message": { "content": content } }))
}

pub fn done(offset: i64, id: &str, tool_use_result: Value) -> Value {
    let content = json!([{ "type": "tool_result", "tool_use_id": id }]);
    event("user", offset, json!({ "message": { "content": content }, "toolUseResult": tool_use_result }))
}

pub fn launched(agent_id: &str) -> Value {
    json!({ "isAsync": true, "status": "async_launched", "agentId": agent_id })
}

/// The start of a background agent.
pub fn agent_launch(offset: i64, id: &str) -> Value {
    let tool = format!("call-{id}");
    json!([
        call(offset, &tool, "Agent", json!({ "prompt": "SYNTHETIC_PROMPT", "run_in_background": true })),
        done(offset + 100, &tool, launched(id)),
    ])
}

/// A chat that started a background agent and ended its turn.
pub fn launch(agent_id: &str) -> Value {
    json!([
        prompt(-50_000),
        open_call(-49_000, "launch", "Agent"),
        done(-48_900, "launch", launched(agent_id)),
        end(-48_000),
    ])
}

pub fn notice_text(id: &str, status: &str) -> String {
    format!("<task-notification><task-id>{id}</task-id><status>{status}</status></task-notification>")
}

pub fn notice(offset: i64, id: &str, status: &str) -> Value {
    event("user", offset, json!({ "message": { "content": notice_text(id, status) } }))
}

/// The notification form of a busy chat. The timestamp is the end of the task, not the delivery time.
pub fn queued_notice(offset: i64, id: &str, status: &str) -> Value {
    let status = if status.is_empty() { String::new() } else { format!("<status>{status}</status>\n") };
    let prompt = format!("<task-notification>\n<task-id>{id}</task-id>\n{status}</task-notification>");
    event("attachment", offset, json!({ "attachment": { "type": "queued_command", "prompt": prompt } }))
}

/// The main chat sends a message, gets its result, and ends its turn.
pub fn send_message(offset: i64, tool_use_result: Value) -> Value {
    let id = format!("send{offset}");
    json!([open_call(offset, &id, "SendMessage"), done(offset + 100, &id, tool_use_result), end(offset + 1000)])
}

pub fn resumed(agent_id: &str) -> Value {
    json!({ "message": "Sent.", "pin": null, "resumedAgentId": agent_id, "success": true })
}

/// The Desktop app ends some turns with a wrap-up tool. Its result ends the turn; the app can write more records after it.
pub fn wrap_up(offset: i64, id: &str, input: Value) -> Value {
    let actions = json!([{ "label": "SYNTHETIC_LABEL", "message": "SYNTHETIC_MESSAGE" }]);
    let input = with(json!({ "recap": "SYNTHETIC_RECAP", "actions": actions }), input);
    json!([call(offset, id, "mcp__ccd_turn__wrap_up", input), answer(offset + 100, id)])
}

pub fn wrap_up_ask(offset: i64, id: &str) -> Value {
    wrap_up(offset, id, json!({ "ask": "SYNTHETIC_ASK?" }))
}

pub fn peer(offset: i64, name: &str, body: &str) -> Value {
    let origin = json!({ "kind": "peer", "name": name, "body": body });
    event("user", offset, json!({ "origin": origin, "message": { "content": "A peer message." } }))
}

/// The signals of a transcript text with the question text switch at `keeps_text`.
pub fn parse(records: &Value, keeps_text: bool) -> Signals {
    let reader = ClaudeReader::default();
    reader.use_question_text(keeps_text);
    reader.parse_signals(&jsonl(records)).unwrap()
}

/// The time of a line in the log of the Claude app.
pub fn local_time(at_ms: f64) -> String {
    let time = js::local_fields(at_ms as i64).unwrap();
    let (month, day) = (time.month + 1, time.day);
    format!("{}-{month:02}-{day:02} {:02}:{:02}:{:02}", time.year, time.hours, time.minutes, time.seconds)
}

/// `utimes` of Node.js, which takes the time as seconds.
pub fn set_file_time(file: &str, at_ms: f64) {
    crate::support::set_modified(file, crate::support::time_from_ms(at_ms)).unwrap();
}

pub fn set_open_file_time(file: &fs::File, at_ms: f64) {
    file.set_modified(crate::support::time_from_ms(at_ms)).unwrap();
}

/// The records that the store of `src/reader-positions.mjs` would have, by the path of their transcript.
#[derive(Default)]
pub struct Saved(pub Mutex<HashMap<String, Value>>);

impl Saved {
    /// The records of a section after a save and a load of the file.
    pub fn of(section: &dyn PositionSection) -> Self {
        let saved = Self::default();
        for record in section.records() {
            let mut entry = Value::Object(record.entry);
            entry["k"] = "x".into();
            entry["guard"] = saved.digest(&record.guard).into();
            let entry = js::parse(&js::stringify(&entry)).unwrap();
            saved.0.lock().unwrap().insert(record.file_path, entry);
        }
        saved
    }
}

impl PositionSource for Saved {
    fn take(&self, file_path: &str) -> Option<Value> {
        self.0.lock().unwrap().remove(file_path)
    }

    fn digest(&self, bytes: &[u8]) -> String {
        Sha256::digest(bytes)[..16].iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// A folder with an app store and a projects folder, and one reader.
pub struct Fixture {
    pub folder: TempDir,
    pub source: ReaderSource,
    pub reader: Arc<ClaudeReader>,
    pub max_bytes: u64,
    pub platform: Platform,
    pub strict: bool,
}

impl Fixture {
    pub fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let source = ReaderSource {
            data_dir: at(&folder, "Claude"),
            projects_dir: at(&folder, "projects"),
            cache_scope: folder.path().to_str().unwrap().to_owned(),
            ..ReaderSource::default()
        };
        let max_bytes = DEFAULT_MAX_JSONL_BYTES;
        Self { folder, source, reader: Arc::default(), max_bytes, platform: Platform::CURRENT, strict: false }
    }

    /// The session `local_root` with this transcript.
    pub fn with_transcript(records: &Value, max_bytes: u64) -> Self {
        let fixture = Self { max_bytes, ..Self::new() };
        let times = json!({ "createdAt": ms(-200_000), "lastActivityAt": NOW, "cwd": "/tmp/synthetic-work" });
        fixture.session("root", with(json!({ "cliSessionId": "cli_root" }), times));
        fixture.write(ROOT, jsonl(records));
        fixture
    }

    /// The session `local_root` with a child log in `project/cli_root`, and more than 256 bytes before its records.
    pub fn with_agent(agent_id: &str, records: &Value, child_records: &Value, max_bytes: u64) -> Self {
        Self::with_far_agent(&child_log(agent_id), records, child_records, max_bytes)
    }

    pub fn with_far_agent(child_file: &str, records: &Value, child_records: &Value, max_bytes: u64) -> Self {
        let fixture = Self { max_bytes, ..Self::new() };
        fixture.session("root", json!({ "cliSessionId": "cli_root" }));
        fixture.write(ROOT, jsonl(&json!([padding(-60_000, 2048), records])));
        fixture.write(child_file, jsonl(child_records));
        fixture
    }

    pub fn path(&self, part: &str) -> String {
        at(&self.folder, part)
    }

    pub fn write(&self, part: &str, text: impl AsRef<[u8]>) {
        let file = self.path(part);
        let folder = Path::new(&file).parent().unwrap();
        // A new file or folder changes the folder of the first path part that is new.
        let changed = Path::new(&file).ancestors().take_while(|path| !path.exists()).last().and_then(Path::parent);
        let changed = changed.map(|folder| folder.to_str().unwrap().to_owned());
        fs::create_dir_all(folder).unwrap();
        fs::write(&file, text).unwrap();
        if let Some(changed) = changed {
            mark_folder_change(&changed);
        }
    }

    pub fn append(&self, part: &str, text: impl AsRef<[u8]>) {
        fs::File::options().append(true).open(self.path(part)).unwrap().write_all(text.as_ref()).unwrap();
    }

    pub fn append_records(&self, part: &str, records: &Value) {
        self.append(part, jsonl(records));
    }

    /// A new file with the old name.
    pub fn replace(&self, part: &str, text: impl AsRef<[u8]>) {
        let next = format!("{part}.replacement");
        self.write(&next, text);
        fs::rename(self.path(&next), self.path(part)).unwrap();
        mark_folder_change(Path::new(&self.path(part)).parent().unwrap().to_str().unwrap());
    }

    pub fn set_time(&self, part: &str, at_ms: f64) {
        set_file_time(&self.path(part), at_ms);
    }

    /// The session file `local_<id>.json`, with the time NOW.
    pub fn session(&self, id: &str, fields: Value) {
        let file = format!("Claude/claude-code-sessions/local_{id}.json");
        self.write(&file, with(json!({ "sessionId": format!("local_{id}") }), fields).to_string());
        self.set_time(&file, NOW);
    }

    pub fn load_scan(&self, scan: &FileScan, now_ms: f64) -> Loaded {
        let load = DesktopLoad {
            max_bytes: self.max_bytes,
            platform: self.platform,
            strict_metadata_read: self.strict,
            max_count: 5000,
            ..DesktopLoad::new(&self.source, scan, now_ms)
        };
        self.reader.load_desktop_code_threads(&load).unwrap()
    }

    pub fn load_all(&self, now_ms: f64) -> Loaded {
        self.load_scan(&FileScan::untrusted(), now_ms)
    }

    pub fn load_at(&self, now_ms: f64) -> Arc<Thread> {
        self.load_all(now_ms).threads.remove(0)
    }

    pub fn load(&self) -> Arc<Thread> {
        self.load_at(NOW)
    }

    /// Appends to the transcript and to a child log, and gives `lifecycle_running` of the next load.
    pub fn step(&self, records: &Value, child: Option<(&str, &Value)>) -> Option<bool> {
        self.append_records(ROOT, records);
        if let Some((agent_id, records)) = child {
            self.append_records(&child_log(agent_id), records);
        }
        self.reader.invalidate(None);
        self.load().lifecycle_running
    }

    /// A watcher saw a change of this file.
    pub fn invalidate(&self, part: &str, index: bool) {
        self.reader.invalidate(Some(&FileChange { file_path: self.path(part), index }));
    }

    /// A scan of an engine whose watcher covers the whole folder and saw only these changes.
    pub fn trusted_scan(&self, changes: &[&str]) -> FileScan {
        let changes = changes.iter().map(|part| FileChange { file_path: self.path(part), index: true }).collect();
        let recursive = vec![self.source.cache_scope.clone()];
        FileScan::trusted(WatchState { changes, recursive, ..WatchState::default() }, Linux)
    }

    pub fn bytes_read(&self) -> u64 {
        self.reader.cache_stats().signal_bytes_read
    }
}

pub fn child_log(agent_id: &str) -> String {
    format!("projects/project/cli_root/subagents/agent-{agent_id}.jsonl")
}

#[cfg(target_os = "linux")]
mod live {
    use std::process::{Child, Command};

    use asb_core::process::{process_start, start};
    use rustix::fs::inotify::{CreateFlags, ReadFlags, Reader, WatchFlags, add_watch, init};
    use rustix::io::Errno;
    use serde_json::{Value, json};

    use super::{Fixture, ms, with};

    /// A live process with a record in the registry of a fixture.
    pub struct Peer {
        child: Child,
        start: String,
    }

    impl Peer {
        pub fn new() -> Self {
            let child = start(Command::new("sleep").arg("60").env_clear()).unwrap();
            let start = process_start(child.id()).unwrap();
            Self { child, start }
        }

        /// The process of the session `local_root` since `started_at`.
        pub fn of(fixture: &Fixture, started_at: i64) -> Self {
            let peer = Self::new();
            peer.write(fixture, json!({ "startedAt": ms(started_at) }));
            peer
        }

        pub fn pid(&self) -> u32 {
            self.child.id()
        }

        pub fn file(&self) -> String {
            format!("sessions/{}.json", self.pid())
        }

        pub fn write(&self, fixture: &Fixture, fields: Value) {
            let record = json!({
                "pid": self.pid(), "procStart": self.start, "sessionId": "cli_root", "hostSessionId": "local_root",
                "name": "synthetic", "status": "idle", "statusUpdatedAt": ms(-40_000),
            });
            fixture.write(&self.file(), with(record, fields).to_string());
        }

        pub fn remove(&self, fixture: &Fixture) {
            std::fs::remove_file(fixture.path(&self.file())).unwrap();
        }

        pub fn end(&mut self) {
            self.child.kill().unwrap();
            self.child.wait().unwrap();
        }
    }

    impl Drop for Peer {
        fn drop(&mut self) {
            drop(self.child.kill());
            drop(self.child.wait());
        }
    }

    /// The opens and closes of the files in one folder.
    pub struct Opens(rustix::fd::OwnedFd);

    impl Opens {
        pub fn of(folder: &str) -> Self {
            let watch = init(CreateFlags::NONBLOCK).unwrap();
            add_watch(&watch, folder, WatchFlags::OPEN | WatchFlags::CLOSE_NOWRITE).unwrap();
            Self(watch)
        }

        /// The files since the last call, each one with true for an open and false for a close.
        pub fn take(&self) -> Vec<(String, bool)> {
            let mut buffer = [std::mem::MaybeUninit::uninit(); 4096];
            let mut reader = Reader::new(&self.0, &mut buffer);
            let mut events = Vec::new();
            loop {
                match reader.next() {
                    Err(Errno::AGAIN) => return events,
                    event => {
                        let event = event.unwrap();
                        assert!(!event.events().contains(ReadFlags::QUEUE_OVERFLOW));
                        let name = event.file_name().map(|name| name.to_str().unwrap().to_owned());
                        events.extend(name.map(|name| (name, event.events().contains(ReadFlags::OPEN))));
                    }
                }
            }
        }

        pub fn count(&self) -> usize {
            self.take().iter().filter(|(_, is_open)| *is_open).count()
        }
    }
}

#[cfg(target_os = "linux")]
pub use live::*;
