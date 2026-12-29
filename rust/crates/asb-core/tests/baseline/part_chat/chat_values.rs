//! The chat readers and the messages against `fixtures/chat.json`, which `fixtures/make-chat.mjs` made with Node.js and the baseline modules.

use std::cell::Cell;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use asb_core::activity::claude_messages::{ClaudeMessages, ClaudeMessagesOptions};
use asb_core::activity::messages::{
    Activity, ActivityRecord, Body, LocalMessages, Machine, MemberActivity, MessageBoard, SeatRow, THREAD_SIZE,
    ThreadFilter, TranscriptMessages,
};
use asb_core::activity::{ActivitySource, Direction, MessageStatus};
use asb_core::chat::ChatError;
use asb_core::chat::agy::{AgyTranscript, read_agy_chat};
use asb_core::chat::claude::read_claude_chat;
use asb_core::chat::codex::read_codex_chat;
use asb_core::chat::mcode::read_mcode_chat;
use asb_core::chat::opencode::{ReadLimits, read_with_limits};
use asb_core::chat::page::{ChatOptions, ChatPage, valid_chat_reply};
use asb_core::chat::pi::read_pi_chat;
use asb_core::data_cache::path_signature;
use asb_core::js;
use asb_core::limits::MAX_CHAT_REPLY_BYTES;
use asb_core::path;
use asb_core::platform::Platform;
use asb_core::safe_file::write_private_file;
use asb_core::usage::buckets::{Period, period_buckets};
use asb_core::usage::scan::path_key;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::claude_messages::NOW_MS;
use super::json_text;
use crate::support::{at, in_own_process};

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let file = std::env::var("ASB_CHAT_VALUES")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/chat.json").into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

/// Compares the JSON texts for each row of a table, so the order of the keys counts too. The fixture has local times of UTC, and a process has one time
/// zone.
fn each(table: &str, test: &str, check: impl Fn(&[Value]) -> (Value, Value)) {
    if in_own_process(&format!("part_chat::chat_values::{test}"), &[("TZ", "UTC")]).is_none() {
        return;
    }
    let rows = items(&VALUES[table]);
    assert!(!rows.is_empty(), "{table}");
    let mut failures = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let (got, wanted) = check(items(row));
        let (got, wanted) = (js::stringify(&got), js::stringify(&wanted));
        if got != wanted {
            let first = got.bytes().zip(wanted.bytes()).take_while(|(left, right)| left == right).count();
            let near = |text: &str| {
                let start = text.floor_char_boundary(first.saturating_sub(300));
                text[start..text.ceil_char_boundary((first + 300).min(text.len()))].to_owned()
            };
            failures.push(format!("row {index}\n  got    {}\n  wanted {}", near(&got), near(&wanted)));
        }
    }
    let shown = failures.iter().take(3).cloned().collect::<Vec<_>>().join("\n");
    assert!(failures.is_empty(), "{table}: {} of {} rows\n{shown}", failures.len(), rows.len());
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn items(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap()
}

/// The bytes of a latin1 text.
fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|character| character as u8).collect()
}

/// The bytes of a list of texts and `[text, times]` pairs.
fn bytes_of(parts: &Value) -> Vec<u8> {
    let part = |part: &Value| match part {
        Value::Array(pair) => latin1(str(&pair[0])).repeat(number(&pair[1]) as usize),
        text => latin1(str(text)),
    };
    items(parts).iter().flat_map(part).collect()
}

/// A long result as its length and its hash.
fn short(value: Value) -> Value {
    let text = js::stringify(&value);
    if js::utf16_len(&text) < 2000 {
        return value;
    }
    let hash: String = Sha256::digest(&text).iter().map(|byte| format!("{byte:02x}")).collect();
    json!({ "bytes": text.len(), "sha256": hash })
}

/// Each page from the newest one to the oldest one, with the key and the range of its cursor. The rest of a cursor is different in each process.
fn walk(
    limit: &Value,
    tools: &Value,
    read: impl Fn(&ChatOptions) -> Result<ChatPage, ChatError>,
    grow: impl FnOnce(),
) -> Value {
    let mut grow = Some(grow);
    let mut pages = Vec::new();
    let mut before: Option<String> = None;
    loop {
        let options = ChatOptions {
            limit: number(limit) as usize,
            tools: *tools == Value::Bool(true),
            before: before.as_deref(),
        };
        let page = match read(&options) {
            Ok(page) => page,
            Err(error) => {
                let kind = match error {
                    ChatError::InvalidCursor => "cursor",
                    ChatError::Missing(_) => "missing",
                    ChatError::Other { .. } => "other",
                };
                pages.push(json!({ "error": kind }));
                break;
            }
        };
        if let Some(grow) = grow.take() {
            grow();
        }
        let mut reply = js::parse(&json_text(&page)).unwrap();
        reply.as_object_mut().unwrap().shift_remove("older");
        let older = page.older.as_deref().map(|older| older.rsplit_once('.').unwrap().0);
        pages.push(json!([short(reply), older]));
        before = page.older;
        if before.is_none() {
            break;
        }
    }
    pages.into()
}

const AGY_ID: &str = "11111111-2222-4333-8444-555555555555";

fn read_file(format: &str, home: &str, file: &str, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    match format {
        "claude" => read_claude_chat(file, options),
        "codex" => read_codex_chat(file, options),
        "agy" => {
            let transcript =
                AgyTranscript { path: file, conversation_id: Some(AGY_ID), home, platform: Platform::CURRENT };
            read_agy_chat(&transcript, options)
        }
        "pi" => read_pi_chat(file, options),
        "mcode" => read_mcode_chat(file, options),
        _ => panic!("{format}"),
    }
}

fn check_file(row: &[Value]) -> (Value, Value) {
    let [format, parts, limit, tools, grown, pages] = row else { panic!() };
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().to_str().unwrap();
    let logs = match str(format) {
        "agy" => path::join(&[home, ".gemini", "antigravity-cli", "brain", AGY_ID, ".system_generated", "logs"]),
        _ => home.to_owned(),
    };
    fs::create_dir_all(&logs).unwrap();
    let file = path::join(&[&logs, "transcript.jsonl"]);
    fs::write(&file, bytes_of(parts)).unwrap();
    let grow = || {
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(&latin1(str(grown))).unwrap();
    };
    (walk(limit, tools, |options| read_file(str(format), home, &file, options), grow), pages.clone())
}

#[test]
fn files_of_each_app() {
    each("files", "files_of_each_app", check_file);
}

/// The tail windows, the 300 turns, and the size of a reply.
#[test]
fn long_files() {
    each("long", "long_files", check_file);
}

/// The label of a `WebFetch` call.
#[test]
fn hosts_of_urls() {
    each("hosts", "hosts_of_urls", |row| {
        let folder = tempfile::tempdir().unwrap();
        let file = at(&folder, "transcript.jsonl");
        let call = json!({ "type": "tool_use", "id": "t", "name": "WebFetch", "input": { "url": row[0] } });
        let record = json!({ "type": "assistant", "message": { "content": [call] } });
        fs::write(&file, record.to_string()).unwrap();
        let options = ChatOptions { limit: 30, tools: true, before: None };
        let page = js::parse(&json_text(&read_claude_chat(&file, &options).unwrap())).unwrap();
        (json!([row[0], page["turns"][0]["label"]]), json!(row))
    });
}

#[test]
fn compressed_codex_logs() {
    each("packed", "compressed_codex_logs", |row| {
        let folder = tempfile::tempdir().unwrap();
        let file = at(&folder, "packed.jsonl");
        fs::write(format!("{file}.zst"), BASE64_STANDARD.decode(str(&row[0])).unwrap()).unwrap();
        (walk(&row[1], &row[2], |options| read_codex_chat(&file, options), || ()), row[3].clone())
    });
}

/// Makes a table with the values as Node.js binds them: each number is a `f64`, which the column can turn into an integer.
fn fill_table(database: &Connection, name: &str, columns: &Value, rows: &Value) {
    let columns: Vec<&str> = items(columns).iter().map(str).collect();
    database.execute_batch(&format!("create table {name} ({}); begin;", columns.join(", "))).unwrap();
    let mut insert =
        database.prepare(&format!("insert into {name} values ({})", vec!["?"; columns.len()].join(", "))).unwrap();
    for row in items(rows) {
        let values = items(row).iter().map(|value| match value {
            Value::Null => SqlValue::Null,
            Value::String(text) => text.clone().into(),
            value => number(value).into(),
        });
        insert.execute(rusqlite::params_from_iter(values)).unwrap();
    }
    drop(insert);
    database.execute_batch("commit").unwrap();
}

#[test]
fn opencode_databases() {
    each("openCode", "opencode_databases", |row| {
        let [tables, limit, tools, page_size, max_messages, pages] = row else { panic!() };
        let folder = tempfile::tempdir().unwrap();
        let file = at(&folder, "opencode.db");
        let database = Connection::open(&file).unwrap();
        for table in items(tables) {
            fill_table(&database, str(&table[0]), &table[1], &table[2]);
        }
        drop(database);
        let count = Cell::new(0);
        let (page_size, max_messages) = (number(page_size) as usize, number(max_messages) as usize);
        let limits = ReadLimits { page_size, max_messages, messages_read: Some(&count) };
        (walk(limit, tools, |options| read_with_limits(&file, "ses_1", options, &limits), || ()), pages.clone())
    });
}

#[test]
fn replies_of_another_machine() {
    each("replies", "replies_of_another_machine", |row| {
        let value = js::parse_lossless(str(&row[0])).unwrap();
        (valid_chat_reply(&value).into(), row[1].clone())
    });
    // The size limit: a reply of exactly 256 KiB, and one with a byte more.
    let turn = |text: String| json!({ "role": "user", "text": text, "atMs": 0, "cut": false });
    let mut turns = vec![turn("\u{1}".repeat(2000)); 21];
    turns.extend((0..5).map(|_| turn("x".repeat(2000))));
    let reply = |turns: &[Value]| json!({ "api": 1, "threadId": "x", "more": false, "turns": turns });
    let missing = MAX_CHAT_REPLY_BYTES as isize - js::stringify(&reply(&turns)).len() as isize;
    turns[25]["text"] = "x".repeat((2000 + missing) as usize).into();
    assert_eq!(js::stringify(&reply(&turns)).len(), MAX_CHAT_REPLY_BYTES);
    assert!(valid_chat_reply(&reply(&turns).into()));
    turns[25]["text"] = "x".repeat((2001 + missing) as usize).into();
    assert!(!valid_chat_reply(&reply(&turns).into()));
}

fn set_time(file: &str, at_ms: &Value) {
    let time = UNIX_EPOCH + Duration::from_millis(number(at_ms) as u64);
    fs::OpenOptions::new().write(true).open(file).unwrap().set_modified(time).unwrap();
}

fn claude_source(projects_dir: String) -> ActivitySource {
    let provider = "claude-desktop-code".into();
    ActivitySource { enabled: true, provider, projects_dir, ..ActivitySource::default() }
}

/// The saved cache with the names of `make-chat.mjs` in place of the file keys, the IDs, and the change times, which are different on each PC.
struct StateForm {
    /// The name in the fixture, and the text on this PC.
    names: Vec<(String, String)>,
}

impl StateForm {
    fn new(files: &[String]) -> Self {
        let mut names = Vec::new();
        for (index, file) in files.iter().enumerate() {
            let stat = path_signature(file).unwrap();
            let number = |value| js::number(value).to_string();
            names.push((format!("@key{index}"), path_key(file)));
            names.push((format!("\"@ino{index}\""), number(stat.ino)));
            names.push((format!("\"@dev{index}\""), number(stat.dev)));
            names.push((format!("\"@ctime{index}\""), number(stat.ctime_ms)));
        }
        Self { names }
    }

    fn outer(&self, text: &str) -> String {
        self.names.iter().fold(text.to_owned(), |text, (name, own)| text.replace(name, own))
    }

    fn inner(&self, text: &str) -> String {
        let mut document = js::parse(text).unwrap();
        for (index, names) in self.names.chunks(4).enumerate() {
            let Some(entry) = document["files"].get_mut(&names[0].1) else { continue };
            entry["ino"] = format!("@ino{index}").into();
            entry["dev"] = format!("@dev{index}").into();
            entry["ctimeMs"] = format!("@ctime{index}").into();
        }
        let text = js::stringify(&document);
        self.names.chunks(4).fold(text, |text, names| text.replace(&names[0].1, &names[0].0))
    }
}

#[test]
fn transcripts_that_change_and_their_saved_cache() {
    each("transcripts", "transcripts_that_change_and_their_saved_cache", |row| {
        let home = tempfile::tempdir().unwrap();
        let (project, state) = (at(&home, "projects/p"), at(&home, "state/cache.json"));
        fs::create_dir_all(&project).unwrap();
        fs::create_dir(at(&home, "state")).unwrap();
        fs::set_permissions(at(&home, "state"), fs::Permissions::from_mode(0o700)).unwrap();
        let files: Vec<String> = items(&row[0]).iter().map(|name| path::join(&[&project, str(name)])).collect();
        let sources = [claude_source(at(&home, "projects"))];
        let clock = Arc::new(AtomicI64::new(0));
        let mut reader: Option<ClaudeMessages> = None;
        let (mut got, mut wanted) = (Vec::new(), Vec::new());
        for (index, step) in items(&row[1]).iter().enumerate() {
            let [writes, is_new, changed, since_ms, rows, counts, saved] = items(step) else { panic!() };
            for write in items(writes) {
                let file = &files[number(&write[0]) as usize];
                fs::write(file, latin1(str(&write[1]))).unwrap();
                set_time(file, &write[2]);
            }
            let form = StateForm::new(&files);
            let old_state = fs::read_to_string(&state).unwrap_or_default();
            if let Some(changed) = changed.as_str() {
                write_private_file(&state, Platform::CURRENT, |file| file.write_all(form.outer(changed).as_bytes()))
                    .unwrap();
            }
            clock.store(NOW_MS + index as i64 * 1000, Ordering::Relaxed);
            if *is_new == true {
                let clock = clock.clone();
                reader = Some(ClaudeMessages::new(ClaudeMessagesOptions {
                    now: Box::new(move || clock.load(Ordering::Relaxed)),
                    log: Box::new(|_| ()),
                    ..ClaudeMessagesOptions::new(home.path().to_str().unwrap(), &state)
                }));
            }
            let reader = reader.as_ref().unwrap();
            let records = reader.records(&sources, number(since_ms));
            let rows_and_texts = records.iter().map(|record| {
                json!([
                    record.id,
                    record.direction.name(),
                    record.from,
                    record.to,
                    record.label,
                    js::number(record.at_ms),
                    record.status.name(),
                    record.reason,
                    record.hash,
                    reader.text(record)
                ])
            });
            let got_rows = short(rows_and_texts.collect());
            let stats = reader.stats();
            let new_state = fs::read_to_string(&state).unwrap_or_default();
            let is_same = new_state == old_state && changed.is_null();
            got.push(json!([
                got_rows,
                [stats.read_bytes, stats.line_bytes_read, stats.lines_read],
                (!is_same).then(|| form.inner(&new_state)),
            ]));
            wanted.push(json!([rows, counts, saved]));
        }
        (got.into(), wanted.into())
    });
}

fn member(value: &Value) -> MemberActivity {
    const REASONS: [&str; 9] =
        ["", "Refused", "Denied", "Dropped", "Expired", "Machine offline", "Too large", "Rate limited", "Not sent"];
    let messages = items(&value["messages"]).iter().map(|message| ActivityRecord {
        id: str(&message["id"]).into(),
        from: message["from"].clone(),
        to: message["to"].clone(),
        at_ms: number(&message["atMs"]),
        status: MessageStatus::from_name(str(&message["status"])).unwrap(),
        reason: REASONS.into_iter().find(|reason| message["reason"] == *reason).unwrap(),
        direction: Direction::from_name(str(&message["direction"])).unwrap(),
        label: str(&message["label"]).into(),
        body: Body {
            text: message["text"].as_str().map(str::to_owned),
            hash: message["hash"].as_str().map(str::to_owned),
            ..Body::default()
        },
    });
    MemberActivity {
        machine_id: str(&value["machineId"]).into(),
        name: str(&value["name"]).into(),
        state: str(&value["state"]).into(),
        last_report_at_ms: number(&value["lastReportAtMs"]),
        messages: messages.collect(),
    }
}

fn thread_filter(value: &Value) -> (ThreadFilter, usize) {
    let text = |key: &str| value[key].as_str().map(str::to_owned);
    let filter = if let (Some(a), Some(b)) = (text("a"), text("b")) {
        ThreadFilter::Pair(a, b)
    } else if let Some(seat) = text("seat") {
        ThreadFilter::Seat(seat)
    } else if let Some(status) = text("status") {
        ThreadFilter::Status(MessageStatus::from_name(&status).unwrap())
    } else {
        ThreadFilter::All(value["from"].as_f64().zip(value["to"].as_f64()))
    };
    (filter, value["limit"].as_f64().map_or(THREAD_SIZE, |limit| limit as usize))
}

#[test]
fn reports_threads_and_member_replies() {
    each("activity", "reports_threads_and_member_replies", |row| {
        let [databases, transcript, members, threads, keys, period, filters, results] = row else { panic!() };
        let home = tempfile::tempdir().unwrap();
        let (folder, project) = (at(&home, "codex/plugin-state/asb-bridge"), at(&home, "projects/p"));
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(&project).unwrap();
        let now = json!(NOW_MS);
        for database in items(databases) {
            let file = path::join(&[&folder, &format!("{}.sqlite", str(&database[0]))]);
            fill_table(&Connection::open(&file).unwrap(), "messages", &database[1], &database[2]);
            set_time(&file, &now);
        }
        let file = path::join(&[&project, "00000000-0000-4000-8000-000000000001.jsonl"]);
        fs::write(&file, latin1(str(transcript))).unwrap();
        set_time(&file, &now);

        let options = ClaudeMessagesOptions {
            now: Box::new(|| NOW_MS),
            ..ClaudeMessagesOptions::new(home.path().to_str().unwrap(), "")
        };
        let claude: Box<dyn TranscriptMessages> = Box::new(ClaudeMessages::new(options));
        let local = LocalMessages::new(at(&home, "none"), Some(claude));
        let codex = ActivitySource {
            enabled: true,
            provider: "codex".into(),
            data_dir: at(&home, "codex"),
            ..ActivitySource::default()
        };
        let sources = [codex, claude_source(at(&home, "projects"))];
        let rows = items(threads).iter().map(|row| {
            let remote_machine_id = row[3].as_str().map(str::to_owned);
            (
                str(&row[0]).to_owned(),
                SeatRow { title: str(&row[1]).into(), provider: str(&row[2]).into(), remote_machine_id },
            )
        });
        let row_keys = items(keys).iter().map(|pair| (str(&pair[0]).to_owned(), str(&pair[1]).to_owned()));
        let period = Period::from_name(str(period)).unwrap();
        let buckets = period_buckets(period, NOW_MS, None, None);
        let records = local.read(&sources, buckets.starts_ms[0], NOW_MS as f64);
        let activity = Activity {
            period,
            now_ms: NOW_MS,
            buckets,
            machine: Machine { machine_id: "a".repeat(16), name: "own".into() },
            board: MessageBoard { rows: rows.collect(), row_keys: row_keys.collect() },
            local: &records,
            members: items(members).iter().map(member).collect(),
        };
        let mut got = vec![short(activity.report(true)), short(activity.report(false))];
        for filter in items(filters) {
            let (filter, limit) = thread_filter(filter);
            got.push(short(activity.thread(&local, &filter, limit).unwrap_or_default()));
        }
        let since_ms = NOW_MS - period.days().unwrap_or(1) * 86_400_000;
        got.push(short(local.records_with_texts(local.read(&sources, since_ms as f64, NOW_MS as f64)).into()));
        (got.into(), results.clone())
    });
}
