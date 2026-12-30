//! `test/activity-messages.test.mjs`: the records of this machine and the merge. The caches and the services are in the tests of the engine;
//! `periodBuckets` is in `part_usage`; the routes, the real machine group, and `validActivity` are in later parts.

use asb_core::limits::MESSAGE_TEXT_LIMIT;
use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use asb_core::activity::claude_messages::{ClaudeMessage, ClaudeMessages, ClaudeMessagesOptions};
use asb_core::activity::messages::{
    Activity, ActivityRecord, Body, LocalMessages, Machine, MemberActivity, MessageBoard, SeatRow, THREAD_SIZE,
    ThreadFilter, TranscriptMessages, status_group, status_reason,
};
use asb_core::activity::{ActivitySource, Direction, MessageStatus};
use asb_core::js;
use asb_core::message_text::body_hash;
use asb_core::sqlite::query_sqlite_json;
use asb_core::usage::buckets::{Period, period_buckets};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::claude_messages::{NOW_MS, iso, uuid};
use super::write;
use crate::support::at;

const X: &str = "00000000-0000-4000-8000-000000000001";
const Y: &str = "00000000-0000-4000-8000-000000000002";
/// The CLI session of the Claude Desktop Code session.
const CLI: &str = "00000000-0000-4000-8000-000000000003";
const CLAUDE_ROW: &str = "claude-desktop-code:local_00000000-0000-4000-8000-000000000004";
const MACHINE: &str = "aaaaaaaaaaaaaaaa";
const MEMBER: &str = "bbbbbbbbbbbbbbbb";
const MINUTE: i64 = 60_000;

fn msg(number: usize) -> String {
    format!("10000000-0000-4000-8000-{number:012}")
}

fn unknown(machine: &str) -> String {
    format!("unknown:{machine}")
}

fn board() -> MessageBoard {
    let row = |id: &str, title: &str, provider: &str| {
        (id.to_owned(), SeatRow { title: title.into(), provider: provider.into(), remote_machine_id: None })
    };
    let rows = [
        row(X, "beta task", "codex"),
        row(Y, "Alpha task", "codex"),
        row(CLAUDE_ROW, "Claude task", "claude-desktop-code"),
    ];
    let row_keys = [(X, X), (Y, Y), (CLI, CLAUDE_ROW)].map(|(key, row)| (key.to_owned(), row.to_owned()));
    MessageBoard { rows: rows.into(), row_keys: row_keys.into() }
}

struct Message {
    id: String,
    peer: String,
    direction: &'static str,
    status: &'static str,
    at_ms: i64,
    text: Option<String>,
    kind: &'static str,
    reason: Option<&'static str>,
}

fn message(number: usize, peer: &str, direction: &'static str, status: &'static str) -> Message {
    let (id, peer) = (msg(number), peer.to_owned());
    Message { id, peer, direction, status, at_ms: NOW_MS - MINUTE, text: None, kind: "message", reason: None }
}

impl Message {
    fn at(self, at_ms: i64) -> Self {
        Self { at_ms, ..self }
    }

    fn text(self, text: impl Into<String>) -> Self {
        Self { text: Some(text.into()), ..self }
    }
}

/// The Bridge databases and transcripts of a made-up machine.
struct Home {
    folder: tempfile::TempDir,
    sources: Vec<ActivitySource>,
    members: Vec<MemberActivity>,
    board: MessageBoard,
    with_claude: bool,
}

/// The records of a home, as a request reads them.
struct Read<'a> {
    home: &'a Home,
    local: LocalMessages,
}

impl Home {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let source = |provider: &str, name: &str, enabled| ActivitySource {
            enabled,
            provider: provider.into(),
            data_dir: at(&folder, name),
            projects_dir: at(&folder, "projects"),
        };
        let sources = vec![
            source("codex", "codex", true),
            source("claude-desktop-code", "claude", true),
            source("opencode", "opencode", true),
            source("codex", "off", false),
        ];
        Self { sources, folder, members: Vec::new(), board: board(), with_claude: false }
    }

    fn bridge_folder(&self, source: &str) -> String {
        at(&self.folder, &format!("{source}/plugin-state/asb-bridge"))
    }

    /// A Bridge database as `bridge/src/bridge.ts` makes it.
    fn bridge(&self, source: &str, owner: &str, messages: impl IntoIterator<Item = Message>) {
        self.bridge_with(source, owner, messages, true);
    }

    /// Without `kind`, the table of an older bridge.
    fn bridge_with(&self, source: &str, owner: &str, messages: impl IntoIterator<Item = Message>, kind: bool) {
        let folder = self.bridge_folder(source);
        fs::create_dir_all(&folder).unwrap();
        let mut database = Connection::open(at(folder, &format!("{owner}.sqlite"))).unwrap();
        let added = if kind { ", kind text not null default 'message', status_reason text" } else { "" };
        let sql = format!(
            "create table messages (id text primary key, peer_id text not null, direction text not null, text text not null,
            status text not null, turn_id text, created_at integer not null{added});"
        );
        database.execute_batch(&sql).unwrap();
        let rows = database.transaction().unwrap();
        for message in messages {
            let text = message.text.unwrap_or_else(|| format!("Synthetic text {}.", message.id));
            let sql =
                "insert into messages (id, peer_id, direction, text, status, created_at) values (?, ?, ?, ?, ?, ?)";
            let values =
                params![message.id, message.peer, message.direction, text, message.status, message.at_ms / 1000];
            rows.execute(sql, values).unwrap();
            if kind {
                let sql = "update messages set kind = ?, status_reason = ? where id = ?";
                rows.execute(sql, params![message.kind, message.reason, message.id]).unwrap();
            }
        }
        rows.commit().unwrap();
    }

    /// The records of the transcript of X; `send` and `receive` make them.
    fn transcript(&mut self, events: impl IntoIterator<Item = Value>) {
        let project = at(&self.folder, "projects/synthetic-project");
        fs::create_dir_all(&project).unwrap();
        write(at(project, &format!("{X}.jsonl")), events);
        self.with_claude = true;
    }

    fn claude(&self) -> ClaudeMessages {
        let options = ClaudeMessagesOptions::new(self.folder.path().to_str().unwrap(), "");
        ClaudeMessages::new(ClaudeMessagesOptions { now: Box::new(|| NOW_MS), ..options })
    }

    fn read(&self) -> Read<'_> {
        let claude = self.with_claude.then(|| Box::new(self.claude()) as Box<dyn TranscriptMessages>);
        Read { home: self, local: LocalMessages::new(at(&self.folder, "oc-state"), claude) }
    }

    fn report(&self) -> Value {
        self.read().report(Period::Days7)
    }

    /// The whole thread, with at most `THREAD_SIZE` messages.
    fn thread(&self, filter: ThreadFilter) -> Value {
        self.read().thread(filter, THREAD_SIZE)
    }
}

impl Read<'_> {
    fn records(&self, period: Period) -> Vec<ActivityRecord> {
        let days = period.days().unwrap_or(1).min(30);
        self.local.read(&self.home.sources, (NOW_MS - days * 86_400_000) as f64, NOW_MS as f64)
    }

    fn answer<T>(&self, period: Period, answer: impl FnOnce(&Activity) -> T) -> T {
        let buckets = period_buckets(period, NOW_MS, None, None);
        let local = self.local.read(&self.home.sources, buckets.starts_ms[0], NOW_MS as f64);
        let machine = Machine { machine_id: MACHINE.into(), name: "engine-a".into() };
        let (board, members) = (self.home.board.clone(), self.home.members.clone());
        answer(&Activity { period, now_ms: NOW_MS, buckets, machine, board, local: &local, members })
    }

    fn report(&self, period: Period) -> Value {
        self.answer(period, |activity| activity.report(true))
    }

    fn thread(&self, filter: ThreadFilter, limit: usize) -> Value {
        self.answer(Period::Days7, |activity| activity.thread(&self.local, &filter, limit)).unwrap()
    }
}

fn pair(a: &str, b: &str) -> ThreadFilter {
    ThreadFilter::Pair(a.into(), b.into())
}

fn seat(seat: impl Into<String>) -> ThreadFilter {
    ThreadFilter::Seat(seat.into())
}

fn list<'a>(reply: &'a Value, key: &str) -> &'a [Value] {
    reply[key].as_array().unwrap()
}

/// These fields of each message, joined.
fn fields(reply: &Value, names: &[&str]) -> Vec<String> {
    let field = |message: &Value, name: &str| message[name].as_str().unwrap_or("-").to_owned();
    let line = |message: &Value| names.iter().map(|name| field(message, name)).collect::<Vec<_>>().join(" | ");
    list(reply, "messages").iter().map(line).collect()
}

fn keys(value: &Value) -> Vec<&str> {
    value.as_object().unwrap().keys().map(String::as_str).collect()
}

fn send_to(id: &str, text: &str, to: &str, at_ms: i64) -> Value {
    let content =
        json!([{ "type": "tool_use", "name": "SendMessage", "id": id, "input": { "to": to, "message": text } }]);
    json!({ "type": "assistant", "sessionId": X, "timestamp": iso(at_ms), "message": { "content": content } })
}

fn send(id: &str, text: &str) -> Value {
    send_to(id, text, "beta-helper", NOW_MS - 60_000)
}

fn receive(id: usize, text: &str, at_ms: i64) -> Value {
    let content = format!(
        "<cross-session-message from-session=\"{X}\" from-name=\"alpha-main\">\n{text}\n</cross-session-message>"
    );
    json!({ "type": "user", "isMeta": true, "uuid": uuid(id), "sessionId": Y, "timestamp": iso(at_ms), "message": { "content": content } })
}

fn from_session(mut event: Value, session: impl Into<Value>) -> Value {
    event["sessionId"] = session.into();
    event
}

fn member(
    machine_id: &str,
    name: &str,
    state: &str,
    last_report_at_ms: i64,
    messages: Vec<ActivityRecord>,
) -> MemberActivity {
    let last_report_at_ms = last_report_at_ms as f64;
    MemberActivity {
        machine_id: machine_id.into(),
        name: name.into(),
        state: state.into(),
        last_report_at_ms,
        messages,
    }
}

fn member_record(
    id: &str,
    from: &str,
    to: &str,
    at_ms: i64,
    direction: Direction,
    status: MessageStatus,
) -> ActivityRecord {
    let (id, from, to, at_ms) = (id.to_owned(), from.into(), to.into(), at_ms as f64);
    ActivityRecord { id, from, to, at_ms, status, reason: "", direction, label: String::new(), body: Body::default() }
}

#[test]
fn a_bridge_to_bridge_message_with_an_out_row_and_an_in_row_is_one_record_and_the_receiver_status_wins() {
    let home = Home::new();
    home.bridge("codex", X, [message(1, Y, "out", "socket-written").at(NOW_MS - 60_000)]);
    home.bridge("codex", Y, [message(1, X, "in", "steered").at(NOW_MS - 59_000)]);
    let wanted = json!([{ "id": msg(1), "from": X, "to": Y, "atMs": NOW_MS - 60_000, "status": "accepted", "reason": "", "local": true,
        "fromLabel": "", "toLabel": "" }]);
    assert_eq!(js::stringify(&home.report()["messages"]), js::stringify(&wanted));
    let text = format!("Synthetic text {}.", msg(1));
    let wanted = json!([{ "id": msg(1), "from": X, "to": Y, "atMs": NOW_MS - 60_000, "status": "accepted", "reason": "", "direction": "both",
        "hash": body_hash(&text), "label": "", "text": text }]);
    let read = home.read();
    let records = read.local.records_with_texts(read.records(Period::Days7));
    assert_eq!(js::stringify(&records.into()), js::stringify(&wanted));
}

#[test]
fn claude_endpoints_count_a_message_from_claude_has_only_the_in_row_a_message_to_claude_only_the_out_row() {
    let home = Home::new();
    home.bridge("codex", Y, [message(2, CLI, "in", "started")]);
    home.bridge("codex", X, [message(3, CLI, "out", "socket-written").at(NOW_MS - 30_000)]);
    let report = home.read().report(Period::Hours24);
    let wanted =
        [[&msg(2), CLAUDE_ROW, Y, "accepted"], [&msg(3), X, CLAUDE_ROW, "written"]].map(|line| line.join(" | "));
    assert_eq!(fields(&report, &["id", "from", "to", "status"]), wanted);
    let seat = list(&report, "seats").iter().find(|seat| seat["id"] == CLAUDE_ROW).unwrap();
    assert_eq!(
        *seat,
        json!({ "id": CLAUDE_ROW, "title": "Claude task", "app": "claude", "machineId": MACHINE, "order": 2 })
    );
}

#[test]
fn idle_notices_stay_out_and_a_file_with_no_kind_column_counts_every_row() {
    let home = Home::new();
    let kind = |number, kind| Message { kind, ..message(number, Y, "out", "delivered") };
    home.bridge("codex", X, [kind(4, "message"), kind(5, "idle-notice"), kind(6, "subscription-expired")]);
    let old = [message(8, X, "in", "held"), message(9, X, "out", "not-sent")];
    home.bridge_with("claude", &uuid(7), old, false);
    let wanted = [[&msg(4), "accepted", ""], [&msg(8), "held", ""], [&msg(9), "not-sent", "Not sent"]]
        .map(|line| line.join(" | "));
    assert_eq!(fields(&home.report(), &["id", "status", "reason"]), wanted);
}

/// Also that a disabled source does not count, and that the OpenCode bridge has its own state folder.
#[test]
fn a_broken_database_file_is_skipped_and_never_fails_the_report() {
    let home = Home::new();
    home.bridge("codex", X, [message(10, Y, "out", "delivered")]);
    fs::write(at(home.bridge_folder("codex"), &format!("{}.sqlite", uuid(11))), "not a database").unwrap();
    fs::write(at(home.bridge_folder("codex"), "notes.sqlite"), "not a session").unwrap();
    home.bridge("off", X, [message(11, Y, "out", "delivered")]);
    home.bridge("opencode", X, [message(12, Y, "out", "delivered")]);
    home.bridge("oc-state", X, [message(13, Y, "out", "delivered")]);
    assert_eq!(fields(&home.report(), &["id"]), [msg(10), msg(13)]);
}

/// One damaged bit in the schema makes `Text` of `text`: the messages count, but they have no text.
#[test]
fn a_bridge_database_with_a_damaged_name_of_the_text_column_gives_its_messages_without_text() {
    let home = Home::new();
    home.bridge("codex", X, [message(10, Y, "out", "delivered")]);
    home.bridge("codex", Y, [message(11, X, "out", "delivered")]);
    let database = Connection::open(at(home.bridge_folder("codex"), &format!("{X}.sqlite"))).unwrap();
    database.execute_batch("alter table messages rename column text to \"Text\"").unwrap();
    assert_eq!(fields(&home.report(), &["id"]), [msg(10), msg(11)]);
    let thread = home.thread(pair(X, Y));
    let texts: Vec<&Value> = list(&thread, "messages").iter().map(|message| &message["text"]).collect();
    assert_eq!(texts, [&Value::Null, &json!(format!("Synthetic text {}.", msg(11)))]);
}

#[test]
fn every_bridge_status_maps_to_its_group_and_every_reason_follows_the_contract() {
    for (group, statuses) in [
        ("accepted", &["accepted", "started", "steered", "delivered"][..]),
        ("written", &["socket-written", "pending"]),
        ("held", &["held"]),
        ("not-sent", &["not-sent", "refused", "denied", "dropped", "expired"]),
        ("unknown", &["unknown", "something-new", ""]),
    ] {
        for status in statuses {
            let groups = [Direction::In, Direction::Out].map(|direction| status_group(status, direction).name());
            assert_eq!(groups, [group; 2], "{status}");
        }
    }
    assert_eq!(status_group("submitting", Direction::In), MessageStatus::Written);
    assert_eq!(status_group("submitting", Direction::Out), MessageStatus::Unknown);
    for (status, text, reason) in [
        ("refused", "x", "Refused"),
        ("denied", "", "Denied"),
        ("dropped", "", "Dropped"),
        ("expired", "", "Expired"),
        ("not-sent", "workLP is not reachable. Nothing sent.", "Machine offline"),
        ("not-sent", "Message too large: 2 MiB.", "Too large"),
        ("not-sent", "Too many messages to this session.", "Rate limited"),
        ("not-sent", "The session refused the message. Nothing sent.", "Refused"),
        ("not-sent", "Some other text.", "Not sent"),
        ("not-sent", "", "Not sent"),
        ("held", "Too many messages", ""),
        ("delivered", "x", ""),
        ("unknown", "is not reachable. Nothing sent.", ""),
    ] {
        assert_eq!(status_reason(status, text), reason, "{status} {text}");
    }
}

#[test]
fn the_report_gives_the_status_reason_group_never_the_status_reason_text() {
    let home = Home::new();
    let reason = Some("workLP is not reachable. Nothing sent.");
    home.bridge("codex", X, [Message { reason, ..message(12, Y, "out", "not-sent") }]);
    let report = home.report();
    assert_eq!(fields(&report, &["status", "reason"]), ["not-sent | Machine offline"]);
    assert!(!js::stringify(&report).contains("workLP"));
}

#[test]
fn seats_row_ids_for_known_endpoints_unknown_for_others_by_title_then_id_and_machines_list_this_machine_first() {
    let mut home = Home::new();
    home.bridge("codex", X, [message(20, Y, "out", "delivered"), message(21, &uuid(99), "out", "delivered")]);
    let other = "c".repeat(16);
    home.members =
        vec![member(MEMBER, "Alpha", "offline", 0, vec![]), member(&other, "zeta", "online", NOW_MS - 1000, vec![])];
    let report = home.report();
    assert_eq!(keys(&report), ["period", "nowMs", "buckets", "machines", "seats", "messages", "truncated"]);
    let machine = |id: &str, name: &str, is_self, state: &str, at_ms| json!({ "machineId": id, "name": name, "self": is_self, "state": state, "lastReportAtMs": at_ms });
    let wanted = [
        machine(MACHINE, "engine-a", true, "local", 0),
        machine(MEMBER, "Alpha", false, "offline", 0),
        machine(&other, "zeta", false, "online", NOW_MS - 1000),
    ];
    assert_eq!(list(&report, "machines"), wanted);
    let seat = |id: &str, title: &str, app: &str, order| json!({ "id": id, "title": title, "app": app, "machineId": MACHINE, "order": order });
    let stranger = unknown(MACHINE);
    let wanted =
        [seat(Y, "Alpha task", "codex", 0), seat(X, "beta task", "codex", 1), seat(&stranger, "Other sessions", "", 2)];
    assert_eq!(list(&report, "seats"), wanted);
    assert_eq!(fields(&report, &["to"]), [Y, &stranger]);
    assert_eq!(
        (&report["period"], &report["nowMs"], &report["truncated"]),
        (&json!("7d"), &json!(NOW_MS), &json!(false))
    );
    assert_eq!(list(&report["buckets"], "startsMs").len(), 7);
}

/// The tests of the envelope, the cut, the newest 60, the total, and the limit.
#[test]
fn a_thread_has_the_newest_messages_oldest_first_the_total_and_local_text_without_the_envelope() {
    let mut home = Home::new();
    let text = |index: usize| match index {
        64 => "z".repeat(2500),
        _ => format!("<cross-session-message from=\"Synthetic\">\nMessage {index}.\n</cross-session-message>"),
    };
    let at_ms = |index: usize| NOW_MS - (65 - index as i64) * MINUTE;
    home.bridge(
        "codex",
        X,
        (0..65).map(|index| message(100 + index, Y, "out", "delivered").at(at_ms(index)).text(text(index))),
    );
    home.bridge("codex", Y, [message(200, CLI, "out", "delivered").at(NOW_MS - 10_000).text("To Claude.")]);
    let record = member_record(&msg(300), &uuid(50), Y, NOW_MS - 5000, Direction::Out, MessageStatus::Accepted);
    home.members = vec![member(MEMBER, "engine-b", "online", NOW_MS, vec![record])];

    let thread = home.thread(pair(Y, X));
    assert_eq!((&thread["total"], list(&thread, "messages").len()), (&json!(65), 60));
    let first = json!({ "id": msg(105), "from": X, "to": Y, "atMs": at_ms(5), "status": "accepted", "reason": "", "fromLabel": "", "toLabel": "",
        "text": "Message 5." });
    assert_eq!(js::stringify(&thread["messages"][0]), js::stringify(&first));
    assert_eq!(thread["messages"][59]["text"], format!("{}…", "z".repeat(MESSAGE_TEXT_LIMIT - 1)));

    let of_seat = home.thread(seat(Y));
    assert_eq!(of_seat["total"], 67);
    let wanted = [format!("{Y} | {CLAUDE_ROW} | To Claude."), format!("{} | {Y} | -", unknown(MEMBER))];
    assert_eq!(fields(&of_seat, &["from", "to", "text"])[58..], wanted);
    assert_eq!(home.thread(seat(unknown(&"f".repeat(16)))), json!({ "total": 0, "messages": [] }));
    // A limit gives the newest messages of that number, oldest first.
    let older = home.read().thread(pair(Y, X), 62);
    let texts = fields(&older, &["text"]);
    assert_eq!((&older["total"], texts.len(), &*texts[0], &*texts[60]), (&json!(65), 62, "Message 3.", "Message 63."));
    assert_eq!(list(&home.read().thread(pair(Y, X), 120), "messages").len(), 65);
}

#[test]
fn thread_limit_120_returns_exactly_the_newest_120_messages_in_oldest_first_order() {
    let home = Home::new();
    let at_ms = |index: usize| NOW_MS - (150 - index as i64) * MINUTE;
    home.bridge("codex", X, (0..150).map(|index| message(8000 + index, Y, "out", "delivered").at(at_ms(index))));
    let read = home.read();
    for (limit, first) in [(THREAD_SIZE, 90), (120, 30)] {
        let thread = read.thread(seat(Y), limit);
        let wanted: Vec<_> =
            (first..150).map(|index| format!("{0} | Synthetic text {0}.", msg(8000 + index))).collect();
        assert_eq!((&thread["total"], fields(&thread, &["id", "text"])), (&json!(150), wanted));
    }
}

/// The records of the made-up member of the test, after `validActivity`.
#[test]
fn the_group_merge_one_record_per_id_with_the_receiver_status_and_the_seats_of_the_member() {
    let mut home = Home::new();
    let secret = "Secret fixture text.";
    home.bridge("codex", X, [message(400, &uuid(60), "out", "socket-written").at(NOW_MS - 120_000).text(secret)]);
    let remote = format!("m:{MEMBER}:{}", uuid(60));
    let row = SeatRow { title: "Remote task".into(), provider: "codex".into(), remote_machine_id: Some(MEMBER.into()) };
    home.board.rows.insert(remote.clone(), row);
    home.board.row_keys.insert(uuid(60), remote.clone());
    let mut received = member_record(&msg(400), X, &uuid(60), NOW_MS - 119_000, Direction::In, MessageStatus::Accepted);
    received.body.text = Some("Leak".into());
    let held = member_record(&msg(401), &uuid(60), &uuid(61), NOW_MS - 60_000, Direction::Out, MessageStatus::Held);
    home.members = vec![member(MEMBER, "engine-b", "online", NOW_MS, vec![received, held])];

    let report = home.report();
    let message = |id: String, from: &str, to: &str, at_ms, status: &str, local| json!({ "id": id, "from": from, "to": to, "atMs": at_ms, "status": status, "reason": "", "local": local, "fromLabel": "", "toLabel": "" });
    let wanted = [
        message(msg(400), X, &remote, NOW_MS - 120_000, "accepted", true),
        message(msg(401), &remote, &unknown(MEMBER), NOW_MS - 60_000, "held", false),
    ];
    assert_eq!(list(&report, "messages"), wanted);
    let seat = list(&report, "seats").iter().find(|seat| seat["id"] == remote.as_str()).unwrap();
    assert_eq!(seat["machineId"], MEMBER);
    assert!(!js::stringify(&report).contains("Leak"));
    // The reply to a member has only the own records, with their text.
    let read = home.read();
    let wanted = json!([{ "id": msg(400), "from": X, "to": uuid(60), "atMs": NOW_MS - 120_000, "status": "written", "reason": "",
        "direction": "out", "hash": body_hash(secret), "label": "", "text": secret }]);
    assert_eq!(Value::from(read.local.records_with_texts(read.records(Period::Days7))), wanted);
}

#[test]
fn five_hundred_bridge_databases_read_cold_and_warm_from_the_cache() {
    let home = Home::new();
    for index in 0..500 {
        let at_ms = NOW_MS - index as i64 * 1000;
        let messages = [message(1000 + index, X, "out", "delivered"), message(5000 + index, Y, "in", "steered")];
        home.bridge("codex", &uuid(1000 + index), messages.map(|message| message.at(at_ms)));
    }
    let read = home.read();
    let started = Instant::now();
    let cold = read.report(Period::Days30);
    let cold_ms = started.elapsed().as_millis();
    let started = Instant::now();
    let warm = read.report(Period::Days30);
    let warm_ms = started.elapsed().as_millis();
    assert_eq!((list(&cold, "messages").len(), &warm), (1000, &cold));
    assert!(cold_ms < 5000 && warm_ms < 300, "cold {cold_ms} ms, warm {warm_ms} ms");
}

#[test]
fn claude_local_sides_pair_with_text_and_an_unpaired_named_target_keeps_its_label() {
    let mut home = Home::new();
    home.transcript([
        send("local-pair", "Pair body."),
        receive(700, "Pair body.", NOW_MS - 59_000),
        send_to("named-target", "Different body.", "beta-helper", NOW_MS - 1000),
    ]);
    let stranger = unknown(MACHINE);
    let message = |id: &str, to: &str, at_ms, to_label: &str| json!({ "id": id, "from": X, "to": to, "atMs": at_ms, "status": "accepted", "reason": "", "local": true, "fromLabel": "", "toLabel": to_label });
    let wanted = [
        message("claude:local-pair", Y, NOW_MS - 60_000, ""),
        message("claude:named-target", &stranger, NOW_MS - 1000, "beta-helper"),
    ];
    assert_eq!(list(&home.report(), "messages"), wanted);
    assert_eq!(fields(&home.thread(pair(X, Y)), &["text"]), ["Pair body."]);
    // The thread of an unknown end keeps the name from the message.
    let names = fields(&home.thread(seat(stranger)), &["id", "fromLabel", "toLabel", "text"]);
    assert_eq!(names, ["claude:named-target |  | beta-helper | Different body."]);
}

#[test]
fn a_thread_reads_the_text_of_claude_transcript_messages_older_than_the_newest_200_of_the_period() {
    let mut home = Home::new();
    let at_ms = NOW_MS - 3 * 86_400_000;
    home.transcript([
        send_to("old-pair", "Old pair body.", "beta-helper", at_ms),
        receive(701, "Old pair body.", at_ms + 1000),
    ]);
    let time = |index: usize| NOW_MS - (205 - index as i64) * MINUTE;
    home.bridge("codex", Y, (0..205).map(|index| message(1000 + index, CLI, "out", "delivered").at(time(index))));
    let report = home.report();
    assert_eq!((list(&report, "messages").len(), &report["messages"][0]["id"]), (206, &json!("claude:old-pair")));
    let thread = home.thread(pair(Y, X));
    assert_eq!(
        fields(&thread, &["id", "from", "to", "text"]),
        [format!("claude:old-pair | {X} | {Y} | Old pair body.")]
    );
    assert_eq!(thread["total"], 1);
}

#[test]
fn local_sends_pair_with_member_deliveries_and_each_unknown_endpoint_keeps_its_machine() {
    let mut home = Home::new();
    home.transcript([
        send("member-pair", "Member body."),
        from_session(send("unknown-pair", "Unknown body."), uuid(880)),
    ]);
    let delivery = |id: &str, from: &str, to: usize, at_ms, text: &str| {
        let mut record = member_record(id, from, &uuid(to), at_ms, Direction::In, MessageStatus::Accepted);
        record.label = "alpha-main".into();
        record.body = Body { text: Some(text.into()), hash: Some(body_hash(text)), ..Body::default() };
        record
    };
    let messages = vec![
        delivery("claude:member-in", X, 881, NOW_MS - 59_000, "Member body."),
        delivery("claude:unknown-in", &uuid(880), 882, NOW_MS - 58_000, "Unknown body."),
    ];
    home.members = vec![member(MEMBER, "engine-b", "online", NOW_MS, messages)];
    let (own, other) = (unknown(MACHINE), unknown(MEMBER));
    let wanted = [
        format!("claude:member-pair | {X} | {other} |  | beta-helper"),
        format!("claude:unknown-pair | {own} | {other} | alpha-main | beta-helper"),
    ];
    assert_eq!(fields(&home.report(), &["id", "from", "to", "fromLabel", "toLabel"]), wanted);
    let texts = ["claude:member-pair | Member body.", "claude:unknown-pair | Unknown body."];
    assert_eq!(fields(&home.thread(seat(other)), &["id", "text"]), texts);
}

/// The two tests of a bridge out row: without the envelope, and with a final newline in the text.
#[test]
fn a_bridge_out_row_pairs_with_a_claude_delivery_using_the_envelope_free_body() {
    for text in ["Mixed body.", "Mixed body.\n"] {
        let mut home = Home::new();
        let text = format!("<cross-session-message from=\"Synthetic\">\n{text}\n</cross-session-message>");
        home.bridge("codex", X, [message(710, CLI, "out", "socket-written").text(text)]);
        home.transcript([receive(711, "Mixed body.", NOW_MS - 59_000)]);
        let wanted = json!({ "id": msg(710), "from": X, "to": Y, "atMs": NOW_MS - 60_000, "status": "accepted", "reason": "", "local": true,
            "fromLabel": "", "toLabel": "" });
        assert_eq!(list(&home.report(), "messages"), [wanted]);
        assert_eq!(fields(&home.thread(pair(X, Y)), &["text"]), ["Mixed body."]);
    }
}

#[test]
fn a_receipt_joins_the_newest_send_of_its_own_sender_not_a_newer_send_of_the_same_text_from_another_sender() {
    let mut home = Home::new();
    // X sends "Done." to Y, and 30 s later Y sends "Done." to X.
    let mut back = from_session(receive(731, "Done.", NOW_MS - 29_000), X);
    back["message"]["content"] = back["message"]["content"].as_str().unwrap().replace(X, Y).into();
    home.transcript([
        send("first-done", "Done."),
        receive(730, "Done.", NOW_MS - 59_000),
        from_session(send_to("second-done", "Done.", "alpha-helper", NOW_MS - 30_000), Y),
        back,
    ]);
    let wanted =
        [format!("claude:first-done | {X} | {Y} | accepted"), format!("claude:second-done | {Y} | {X} | accepted")];
    assert_eq!(fields(&home.report(), &["id", "from", "to", "status"]), wanted);
}

#[test]
fn a_send_from_an_unknown_sender_still_joins_a_receipt_of_the_same_text() {
    let mut home = Home::new();
    home.transcript([from_session(send("stranger-done", "Done."), uuid(99)), receive(732, "Done.", NOW_MS - 59_000)]);
    let wanted = [format!("claude:stranger-done | {} | {Y} | accepted", unknown(MACHINE))];
    assert_eq!(fields(&home.report(), &["id", "from", "to", "status"]), wanted);
}

#[test]
fn reports_have_no_text_and_member_replies_put_text_on_only_the_newest_200_of_205_records() {
    let mut home = Home::new();
    let event = |index: i64| {
        send_to(&format!("limit-{index:03}"), &format!("Body {index}."), "beta-helper", NOW_MS - (205 - index) * 1000)
    };
    home.transcript((0..205).map(event));
    let report = home.report();
    assert_eq!(list(&report, "messages").len(), 205);
    assert!(list(&report, "messages").iter().all(|message| message.get("text").is_none()));
    let read = home.read();
    let records = read.local.records_with_texts(read.records(Period::Days7));
    assert_eq!(records.len(), 205);
    for (index, record) in records.iter().enumerate() {
        let body = format!("Body {index}.");
        assert_eq!(record["text"], if index < 5 { Value::Null } else { body.as_str().into() });
        assert_eq!((&record["label"], &record["hash"]), (&json!("beta-helper"), &json!(body_hash(body))));
        assert_eq!(
            keys(record),
            ["id", "from", "to", "atMs", "status", "reason", "direction", "hash", "label", "text"]
        );
    }
}

/// Both times are equal in JavaScript, so the ID gives the order.
#[test]
fn messages_at_minus_zero_and_zero_go_in_the_order_of_their_ids() {
    let record = |id: &str, at_ms: f64| {
        let record = member_record(id, X, Y, 0, Direction::Out, MessageStatus::Accepted);
        ActivityRecord { at_ms, ..record }
    };
    let records = Home::new().read().local.records_with_texts(vec![record("b", -0.0), record("a", 0.0)]);
    assert_eq!(records.iter().map(|record| &record["id"]).collect::<Vec<_>>(), ["a", "b"]);
}

/// The reads of message texts from the transcripts and from the databases.
#[derive(Default)]
struct TextReads {
    claude: AtomicUsize,
    bridge: AtomicUsize,
}

struct CountedClaude(ClaudeMessages, Arc<TextReads>);

impl TranscriptMessages for CountedClaude {
    fn records(&self, sources: &[ActivitySource], since_ms: f64) -> Vec<ClaudeMessage> {
        self.0.records(sources, since_ms)
    }

    fn text(&self, message: &ClaudeMessage) -> Option<String> {
        self.1.claude.fetch_add(1, Ordering::Relaxed);
        self.0.text(message)
    }
}

/// The tests of a report with and without labels, and of the thread that reads the texts.
#[test]
fn a_report_reads_no_body_and_has_no_text_and_the_thread_still_reads_the_text() {
    let mut home = Home::new();
    home.bridge("codex", X, [message(721, Y, "out", "delivered").text("Bridge body.")]);
    home.transcript([send("report-only", "Transcript body.")]);
    let reads = Arc::<TextReads>::default();
    let count = || (reads.claude.load(Ordering::Relaxed), reads.bridge.load(Ordering::Relaxed));
    let counted = reads.clone();
    let query = move |file: &str, sql: &str| {
        counted.bridge.fetch_add(usize::from(sql.contains("select id, text")), Ordering::Relaxed);
        query_sqlite_json(file, sql)
    };
    let claude = Box::new(CountedClaude(home.claude(), reads.clone()));
    let read = Read { home: &home, local: LocalMessages::with_query("", Some(claude), Box::new(query)) };

    let report = read.report(Period::Days7);
    let wanted = [format!("{} |  | ", msg(721)), "claude:report-only |  | beta-helper".into()];
    assert_eq!(fields(&report, &["id", "fromLabel", "toLabel"]), wanted);
    let phone_report = read.answer(Period::Days7, |activity| activity.report(false));
    assert_eq!(fields(&phone_report, &["id"]), [&msg(721), "claude:report-only"]);
    const KEYS: [&str; 9] = ["id", "from", "to", "atMs", "status", "reason", "local", "fromLabel", "toLabel"];
    for (report, wanted) in [(&report, &KEYS[..]), (&phone_report, &KEYS[..7])] {
        assert!(list(report, "messages").iter().all(|message| keys(message) == wanted));
        let text = js::stringify(report);
        assert!(!text.contains("Transcript body.") && !text.contains("Bridge body."));
    }
    assert_eq!(count(), (0, 0));
    assert_eq!(fields(&read.thread(seat(X), THREAD_SIZE), &["text"]), ["Bridge body.", "Transcript body."]);
    assert_eq!(count(), (1, 1));
}

#[test]
fn pairing_takes_incoming_rows_oldest_first_and_the_newest_free_send_within_both_time_bounds() {
    let mut home = Home::new();
    let send = |id: &str, text: &str, at_ms| send_to(id, text, "beta-helper", at_ms);
    home.transcript([
        send("older-send", "Same.", NOW_MS - 10_000),
        send("newer-send", "Same.", NOW_MS - 5000),
        receive(800, "Same.", NOW_MS),
        receive(801, "Same.", NOW_MS + 1000),
        send("too-late", "Skewed.", NOW_MS + 120_001),
        receive(802, "Skewed.", NOW_MS),
        send("too-early", "Delayed.", NOW_MS - 86_400_001),
        receive(803, "Delayed.", NOW_MS),
    ]);
    let report = home.report();
    let targets: HashMap<_, _> =
        list(&report, "messages").iter().map(|message| (message["id"].as_str().unwrap(), &message["to"])).collect();
    assert_eq!(targets.len(), 6);
    assert_eq!((targets["claude:newer-send"], targets["claude:older-send"]), (&json!(Y), &json!(Y)));
    assert!([802, 803].iter().all(|id| targets.contains_key(&*format!("claude:{}", uuid(*id)))));
}

#[test]
fn a_status_thread_has_the_messages_of_one_status_group_in_the_reply_shape_of_a_session_thread() {
    let home = Home::new();
    let at = |number, status, seconds: i64| {
        message(number, Y, "out", status).at(NOW_MS - seconds * 1000).text(format!("{status} text."))
    };
    home.bridge(
        "codex",
        X,
        [at(600, "delivered", 40), at(601, "not-sent", 30), at(602, "refused", 20), at(603, "held", 10)],
    );
    let thread = |status| home.thread(ThreadFilter::Status(status));
    let failed = thread(MessageStatus::NotSent);
    let wanted = [
        format!("{} | {X} | {Y} | not-sent | Not sent | not-sent text.", msg(601)),
        format!("{} | {X} | {Y} | not-sent | Refused | refused text.", msg(602)),
    ];
    assert_eq!(failed["total"], 2);
    assert_eq!(fields(&failed, &["id", "from", "to", "status", "reason", "text"]), wanted);
    let names = ["id", "from", "to", "atMs", "status", "reason", "fromLabel", "toLabel", "text"];
    assert_eq!(keys(&failed["messages"][0]), names);
    assert_eq!(fields(&thread(MessageStatus::Held), &["id"]), [msg(603)]);
    assert_eq!(thread(MessageStatus::Unknown), json!({ "total": 0, "messages": [] }));
}

/// The tests of all messages, with and without a time span.
#[test]
fn a_time_thread_has_the_messages_from_until_before_to_of_the_period_with_the_limit_and_none_outside_the_period() {
    let home = Home::new();
    home.bridge(
        "codex",
        X,
        (0..4).map(|index| message(950 + index, Y, "out", "delivered").at(NOW_MS - (4 - index as i64) * MINUTE)),
    );
    let read = home.read();
    let thread = |span: Option<(i64, i64)>, limit| {
        let filter = ThreadFilter::All(span.map(|(from, to)| (from as f64, to as f64)));
        read.answer(Period::Hours24, |activity| activity.thread(&read.local, &filter, limit))
    };
    let ids = |span, limit| {
        let reply = thread(span, limit).unwrap();
        assert!(
            fields(&reply, &["id", "text"])
                .iter()
                .all(|line| line.split_once(" | Synthetic text ").is_some_and(|(id, text)| format!("{id}.") == text))
        );
        (reply["total"].as_u64().unwrap(), fields(&reply, &["id"]))
    };
    let numbers = |first: usize, last: usize| (first..=last).map(msg).collect::<Vec<_>>();
    assert_eq!(ids(Some((NOW_MS - 3 * MINUTE, NOW_MS - MINUTE)), 60), (2, numbers(951, 952)));
    assert_eq!(ids(Some((NOW_MS - 3 * MINUTE, NOW_MS - MINUTE + 1)), 60), (3, numbers(951, 953)));
    assert_eq!(ids(Some((NOW_MS - 5 * MINUTE, NOW_MS)), 1), (4, numbers(953, 953)));
    assert_eq!(ids(None, 60), (4, numbers(950, 953)));
    assert_eq!(ids(None, 2), (4, numbers(952, 953)));
    // Both ends must be inside the period: from the first bucket start to the end of the last bucket.
    assert_eq!(thread(Some((NOW_MS - 25 * 60 * MINUTE, NOW_MS)), 60), None);
    assert_eq!(thread(Some((NOW_MS - MINUTE, NOW_MS + 120 * MINUTE)), 60), None);
}
