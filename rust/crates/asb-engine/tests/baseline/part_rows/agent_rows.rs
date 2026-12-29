//! The board rows of `antigravity-data.test.mjs` and `mcode-data.test.mjs`: the loader with the readers of agy and mcode, and made-up processes. The
//! threads that the readers give are in `asb-core`; the tracker of read marks is in a later part. Unix only: the records need a file mode.

use std::collections::HashSet;

use asb_core::agy::records::{AgyRecord, agy_record};
use asb_core::agy::rows::AgyReader;
use asb_core::agy::screen::KittyTools;
use asb_core::claude::remote::RemoteReader;
use asb_core::mcode::rows::{McodeReader, McodeTools};
use asb_core::sources::{AppSourceRegistry, RegistryOptions};
use asb_core::sqlite::query_sqlite_json;
use asb_engine::watch_paths::{WatchOptions, source_watch_paths};

use super::stores::{DAY, MINUTE, Stores, by_external_id};
use super::*;

const QUIET: &str = "No news from the agy session for 10 minutes.";

// agy

fn agy_id(number: usize) -> String {
    format!("{number:08}-a221-41ba-96c9-1c571ac0565b")
}

/// A home where agy 400 lives, with no kitty.
fn agy_home(platform: Platform) -> Stores {
    let mut home = Stores::new(&[("antigravity", "agy")]);
    let tools = KittyTools {
        home: home.home().to_owned(),
        proc_dir: home.at("no-proc"),
        start_of: Box::new(|pid| (pid == 400).then(|| "4377321".to_owned())),
        exec: Box::new(|_, _| panic!("no kitty call")),
        wait: Box::new(|_| {}),
    };
    home.loader.readers.agy = Arc::new(AgyReader::new(platform, tools));
    home
}

/// Writes one record; `null` removes a field.
fn put(home: &Stores, number: usize, extra: Value) {
    let record = json!({ "conversationId": agy_id(number), "workspace": home.at("ws"), "state": "working", "stateAtMs": NOW - MINUTE,
        "createdAtMs": NOW - 5 * MINUTE, "agyPid": 400, "agyStartTicks": "4377321", "kittyWindowId": "1" });
    let mut record = with(&record, extra);
    record.as_object_mut().unwrap().retain(|_, value| !value.is_null());
    home.write(&format!("agy/{}.json", agy_id(number)), record.to_string(), NOW);
}

fn child(home: &Stores, number: usize, state: &str, pid: usize) {
    put(home, number, json!({ "state": state, "agyPid": pid, "parentConversationId": agy_id(1) }));
}

/// These fields of the row of one session.
fn agy_row(board: &Board, number: usize, names: &[&str]) -> Value {
    by_external_id(board, names).remove(&agy_id(number)).unwrap()
}

#[test]
fn windows_rows_without_a_pid_show_hook_state_until_quiet_and_are_removed_after_seven_days() {
    let home = agy_home(Platform::Windows);
    put(&home, 1, json!({ "agyPid": null, "agyStartTicks": null }));
    write(&home.at(&format!("agy/{}.title", agy_id(1))), "Windows title");
    let row = |now_ms| agy_row(&home.scan(now_ms), 1, &["title", "state"]);
    assert_eq!(row(NOW), json!(["Windows title", "working"]));
    assert_eq!(row(NOW + 11 * MINUTE), json!(["Windows title", "unknown"]));
    assert!(home.scan(NOW + 7 * DAY).threads.is_empty());
    fs::remove_dir(home.at("agy")).expect("the folder is empty");
}

/// "Antigravity CLI is a default source with [...] a watch path": the settings of the source are in `asb-core`.
#[test]
fn the_default_agy_source_gives_rows_and_a_watch_path() {
    let mut home = agy_home(Platform::Linux);
    let env = Env::from([("XDG_STATE_HOME".to_owned(), home.home().to_owned())]);
    let options = RegistryOptions::new(home.home(), &env, Platform::Linux);
    let registry = AppSourceRegistry::new(&RegistryOptions { discover_personal: false, ..options }).unwrap();
    home.sources = registry.read().into_iter().filter(|source| source.id() == "antigravity").collect();
    let folder = home.at("asb/agy");
    assert_eq!(home.sources[0].data_dir(), folder);
    fs::create_dir_all(home.at("asb")).unwrap();
    put(&home, 1, json!({}));
    fs::rename(home.at("agy"), &folder).unwrap();
    let board = home.scan(NOW);
    assert_eq!(board.providers[0].status, "ready");
    let names = ["sourceId", "providerLabel", "canOpen"];
    assert_eq!(agy_row(&board, 1, &names), json!(["antigravity", "Antigravity CLI", false]));
    let remote = Arc::new(RemoteReader::default());
    let options =
        WatchOptions { config_path: "", home: home.home(), env: &env, platform: Platform::Linux, remote: &remote };
    let specs = source_watch_paths(&home.sources, &options);
    let [spec] = &specs[..] else { panic!("{} paths", specs.len()) };
    assert_eq!((&spec.path, spec.source, spec.optional), (&folder, Some("antigravity"), true));
    let (one, two) = (agy_id(1), agy_id(2));
    let names = [
        format!("{one}.json"),
        format!("{one}.title"),
        String::new(),
        format!("{one}.json.{two}.tmp"),
        format!("{one}.title.{two}.tmp"),
        "notes.json".to_owned(),
    ];
    assert_eq!(names.map(|name| spec.accepts(&name, false)), [true, true, true, false, false, false]);
}

#[test]
fn each_live_state_gives_its_row_status() {
    let home = agy_home(Platform::Linux);
    for (number, state) in [(1, "idle"), (2, "working"), (3, "question"), (4, "done"), (5, "failed")] {
        put(&home, number, json!({ "state": state }));
    }
    let board = home.scan(NOW);
    let row = |number, names: &[&str]| agy_row(&board, number, names);
    let names = "id provider providerLabel surface title cwd canOpen appDeepLink state";
    let id = format!("agy:{}", agy_id(2));
    assert_eq!(
        row(2, &names.split(' ').collect::<Vec<_>>()),
        json!([id, "antigravity", "Antigravity CLI", "cli", "ws · 00000002", home.at("ws"), false, "", "working"])
    );
    assert_eq!(row(1, &["state", "reason"]), json!(["idle", "The CLI session has no task yet."]));
    assert_eq!(row(3, &["state", "questionPending", "actionRequired"]), json!(["waiting", true, null]));
    let names = ["state", "lastOutcome", "completionAtMs", "failedAtMs"];
    assert_eq!(row(4, &names), json!(["idle", "", NOW - MINUTE, 0]));
    assert_eq!(row(5, &names), json!(["idle", "failed", 0, NOW - MINUTE]));
}

#[test]
fn an_agy_subagent_counts_on_its_parent_without_changing_the_parent_state_or_getting_a_card() {
    let home = agy_home(Platform::Linux);
    put(&home, 1, json!({ "state": "idle" }));
    // The parent of this one has no record.
    put(&home, 3, json!({ "parentConversationId": agy_id(4) }));
    for state in ["working", "failed"] {
        put(&home, 2, json!({ "parentConversationId": agy_id(1), "agentName": "research", "state": state }));
        let board = home.scan(NOW);
        assert_eq!(ids(&board), [format!("agy:{}", agy_id(1))], "{state}");
        assert_eq!(agy_row(&board, 1, &["subagentCount", "state", "lastOutcome"]), json!([1, "idle", ""]), "{state}");
    }
}

#[test]
fn a_root_counts_its_working_subagents_in_background_agents() {
    let home = agy_home(Platform::Linux);
    put(&home, 1, json!({ "state": "idle" }));
    put(&home, 2, json!({ "state": "idle" }));
    let counts = || {
        let board = home.scan(NOW);
        [1, 2].map(|number| agy_row(&board, number, &["backgroundAgents"])[0].clone())
    };
    assert_eq!(counts(), ["absent", "absent"], "no child");
    child(&home, 10, "working", 400);
    assert_eq!(counts(), [json!(1), json!("absent")]);
    child(&home, 11, "question", 400);
    assert_eq!(counts(), [json!(2), json!("absent")]);
    child(&home, 11, "done", 400);
    assert_eq!(counts()[0], 1, "a done child does not count");
    child(&home, 11, "working", 401);
    assert_eq!(counts()[0], 1, "a child that is not live does not count");
    child(&home, 12, "working", 400);
    assert_eq!(counts(), [json!(2), json!("absent")]);
}

#[test]
fn a_record_whose_agy_ended_or_whose_pid_was_reused_is_not_live() {
    let home = agy_home(Platform::Linux);
    let ended = |state: &str| json!({ "state": state, "agyPid": 401, "agyStartTicks": "1" });
    put(&home, 1, ended("working"));
    put(&home, 2, json!({ "state": "question", "agyStartTicks": "999" }));
    put(&home, 3, json!({ "state": "idle", "agyPid": null, "agyStartTicks": null }));
    put(&home, 4, ended("done"));
    put(&home, 5, ended("failed"));
    let board = home.scan(NOW);
    let names = ["state", "reason", "processEnded", "failedAtMs"];
    let unknown = json!(["unknown", "The agy process ended during a task.", "absent", 0]);
    for number in [1, 2] {
        assert_eq!(agy_row(&board, number, &names), unknown, "{number}");
    }
    for number in [3, 4, 5] {
        assert_eq!(agy_row(&board, number, &names[..2]), json!(["idle", "The agy process ended."]), "{number}");
    }
    assert_eq!(agy_row(&board, 4, &["completionAtMs"]), json!([NOW - MINUTE]));
    assert_eq!(agy_row(&board, 5, &["lastOutcome"]), json!(["failed"]));
    // A quit during a turn (Esc, then /exit, gives no event) is no failure.
    for state in ["working", "question"] {
        put(&home, 6, json!({ "state": state }));
        assert_ne!(agy_row(&home.scan(NOW), 6, &["state"]), json!(["unknown"]), "{state}");
        put(&home, 6, ended(state));
        let row = agy_row(&home.scan(NOW), 6, &["state", "processEnded", "failedAtMs", "lastOutcome"]);
        assert_eq!(row, json!(["unknown", "absent", 0, ""]), "{state}");
    }
}

#[test]
fn an_agy_turn_with_no_newer_signal_becomes_unknown_after_ten_minutes() {
    let home = agy_home(Platform::Linux);
    let transcript = format!(".gemini/antigravity-cli/brain/{}/transcript.jsonl", agy_id(2));
    home.write(&transcript, "", NOW - 20_000);
    // Off the 30 s grid, so the quiet deadline is the next check.
    let old = NOW - 10 * MINUTE - 3_000;
    put(&home, 1, json!({ "event": "PreInvocation", "stateAtMs": old }));
    put(&home, 2, json!({ "stateAtMs": old, "transcriptMtimePath": home.at(&transcript) }));
    put(&home, 3, json!({ "stateAtMs": old, "background": true }));
    put(&home, 4, json!({ "state": "question", "stateAtMs": NOW - 11 * MINUTE }));
    let state = |now_ms, number| agy_row(&home.scan(now_ms), number, &["state"])[0].clone();
    let board = home.scan(NOW);
    let quiet = agy_row(&board, 1, &["state", "reason", "completionAtMs", "failedAtMs"]);
    assert_eq!(quiet, json!(["unknown", QUIET, 0, 0]));
    assert_eq!(agy_row(&board, 4, &["state", "questionPending"]), json!(["waiting", true]));
    assert_eq!([2, 3].map(|number| agy_row(&board, number, &["state"])), [json!(["working"]), json!(["working"])]);
    assert_eq!(state(NOW + 7 * HOUR, 4), "waiting");
    let early = home.scan(NOW - 8_000);
    assert_eq!(early.hidden.next_status_check_at_ms, (old + 10 * MINUTE + 1) as f64);
    assert_eq!([state(old + 10 * MINUTE, 1), state(old + 10 * MINUTE + 1, 1)], ["working", "unknown"]);
    assert_eq!(state(NOW + 20 * MINUTE, 3), "working");
    set_file_time(&home.at(&transcript), NOW + 2 * MINUTE);
    assert_eq!(state(NOW + 2 * MINUTE, 2), "working");
    put(&home, 1, json!({ "state": "done", "event": "Stop", "stateAtMs": NOW + MINUTE }));
    let done = agy_row(&home.scan(NOW + MINUTE), 1, &["state", "completionAtMs"]);
    assert_eq!(done, json!(["idle", NOW + MINUTE]));
}

// mcode

const MCODE_TABLES: &str = "
    create table local_runtime_sessions (session_id text primary key, workspace_dir text, title text, status text, archived integer, visibility text,
        session_kind text, session_type text, parent_session_id text, created_at_ms integer, updated_at_ms integer, extra_data_json text,
        history_relative_dir text, columnar_version integer, record_json text);
    create table local_runtime_session_locks (session_id text primary key, owner_id text, owner_kind text, acquired_at_ms integer, expires_at_ms integer);
    create table questionnaire_requests (request_id text primary key, session_id text, status text, created_at integer, request_json text);
    create table local_runtime_background_tasks (task_id integer primary key, owner_session_id text, kind text, status text, created_at_ms integer,
        updated_at_ms integer, ended_at_ms integer, record_json text, delivered_at_ms integer, is_deleted integer);";

fn mcode_id(number: usize) -> String {
    format!("mvs_{number:032}")
}

fn insert(table: &str, row: &Value) -> String {
    let row = row.as_object().unwrap();
    let values = row.values().map(|value| match value {
        Value::String(text) => format!("'{}'", text.replace('\'', "''")),
        value => value.to_string(),
    });
    let (names, values): (Vec<_>, Vec<_>) = (row.keys().cloned().collect(), values.collect());
    format!("insert into {table} ({}) values ({});", names.join(", "), values.join(", "))
}

fn session(number: usize, extra: Value) -> String {
    let row = json!({ "session_id": mcode_id(number), "workspace_dir": "/work/demo", "title": format!("Session {number}"), "status": "idle",
        "archived": 0, "visibility": "visible", "session_kind": "conversation", "session_type": "main", "parent_session_id": null,
        "created_at_ms": NOW - MINUTE, "updated_at_ms": NOW - number as i64 * 1000, "extra_data_json": "{}",
        "history_relative_dir": format!("2026/12/17/session-{number}"), "columnar_version": 3, "record_json": "PRIVATE_RECORD" });
    insert("local_runtime_sessions", &with(&row, extra))
}

/// The lock of a turn. The process 4242 lives.
fn lock(number: usize, owner: &str) -> String {
    let row = json!({ "session_id": mcode_id(number), "owner_id": owner, "owner_kind": "turn", "acquired_at_ms": NOW - 5000,
        "expires_at_ms": NOW + MINUTE });
    insert("local_runtime_session_locks", &row)
}

fn mcode_question(number: usize) -> String {
    let row = json!({ "request_id": format!("question-{number}"), "session_id": mcode_id(number), "status": "pending",
        "created_at": NOW - 1000, "request_json": "PRIVATE_QUESTION" });
    insert("questionnaire_requests", &row)
}

/// A running task of the process `pid`.
fn task(number: usize, kind: &str, pid: usize, extra: Value) -> String {
    let record = json!({ "description": "PRIVATE_TASK",
        "metadata": { "command": "PRIVATE_COMMAND", "runtimeOwnerId": format!("background-task:{pid}:instance.uuid") } });
    let row = json!({ "owner_session_id": mcode_id(number), "kind": kind, "status": "running", "created_at_ms": NOW - 9000,
        "updated_at_ms": NOW - 8000, "record_json": record.to_string(), "is_deleted": 0 });
    insert("local_runtime_background_tasks", &with(&row, extra))
}

const LIVE_TURN: &str = "turn-lease:4242:instance.uuid";
const DEAD_TURN: &str = "turn-lease:4343:instance.uuid";

/// The board of a store with these rows, without a hook record or a live mcode.
fn mcode_board(rows: &[String]) -> Board {
    mcode_board_with(rows, None, None)
}

/// The same with the session of a live mcode process, or of a hook record of the live process 5151.
fn mcode_board_with(rows: &[String], live: Option<String>, hooked: Option<String>) -> Board {
    let mut home = Stores::new(&[("mcode", "mcode")]);
    home.sql("mcode/v2/sqlite/runtime-state.sqlite", &format!("{MCODE_TABLES}{}", rows.concat()));
    let records: Vec<AgyRecord> = hooked.iter().map(|id| hook_record(id)).collect();
    let live: HashSet<String> = live.into_iter().collect();
    let tools = McodeTools {
        platform: Platform::Linux,
        proc_dir: home.at("no-proc"),
        records_dir: home.at("no-records"),
        query: Box::new(|database, sql| query_sqlite_json(database, sql)),
        is_alive: Box::new(|pid| pid == 4242),
        hook_records: Box::new(move |()| records.clone()),
        start_of: Box::new(|pid| (pid == 5151).then(|| "777".to_owned())),
        live_sessions: Box::new(move |()| Some(live.clone())),
        find_executable: Box::new(|_| Ok(None)),
        start: Box::new(|_, _, _| panic!("no program starts")),
    };
    home.loader.readers.mcode = Arc::new(McodeReader::new(tools));
    let board = home.scan(NOW);
    assert_eq!(board.providers[0].status, "ready");
    let json = board.to_json();
    assert!(!json.contains("PRIVATE_") && !json.contains("instance.uuid"), "{json}");
    board
}

fn hook_record(id: &str) -> AgyRecord {
    let record = json!({ "conversationId": id, "workspace": "/work/demo", "state": "question", "stateAtMs": NOW - 2000, "createdAtMs": NOW - 9000,
        "agyPid": 5151, "agyStartTicks": "777" });
    agy_record(&record, id, "/home/u").unwrap()
}

fn mcode_row(board: &Board, number: usize, names: &[&str]) -> Value {
    by_external_id(board, names).remove(&mcode_id(number)).unwrap()
}

#[test]
fn statuses_follow_live_locks_and_terminal_session_states() {
    let status = |number, status: &str| session(number, json!({ "status": status }));
    let board = mcode_board(&[
        status(1, "started"),
        lock(1, LIVE_TURN),
        status(2, "started"),
        lock(2, DEAD_TURN),
        status(3, "started"),
        status(4, "idle"),
        status(5, "error"),
        status(6, "aborted"),
        status(7, "interrupted"),
        status(8, "started"),
        lock(8, "not-a-turn-owner"),
    ]);
    let states = (1..=8).map(|number| mcode_row(&board, number, &["state"])[0].clone()).collect::<Vec<_>>();
    assert_eq!(states, ["working", "unknown", "unknown", "idle", "idle", "idle", "idle", "unknown"]);
    assert_eq!(mcode_row(&board, 1, &["workingSinceMs"]), json!([NOW - 5000]));
    let reason = "The last turn did not end, and no live MiniMax Code process holds it.";
    assert_eq!(mcode_row(&board, 2, &["reason"]), json!([reason]));
    let failed = json!(["The last task failed.", "failed", NOW - 5000]);
    assert_eq!(mcode_row(&board, 5, &["reason", "lastOutcome", "failedAtMs"]), failed);
}

#[test]
fn a_pending_question_with_a_live_turn_overrides_the_stored_terminal_state_without_reading_its_text() {
    let answered = json!({ "request_id": "answered", "session_id": mcode_id(1), "status": "answered", "created_at": NOW + 1000,
        "request_json": "PRIVATE_QUESTION" });
    let board = mcode_board(&[
        session(1, json!({})),
        lock(1, LIVE_TURN),
        mcode_question(1),
        insert("questionnaire_requests", &answered),
    ]);
    let waiting = json!(["waiting", "The current tool is waiting for an answer.", true]);
    assert_eq!(mcode_row(&board, 1, &["state", "reason", "questionPending"]), waiting);
}

#[test]
fn a_pending_question_without_a_live_turn_or_in_an_archived_session_does_not_wait() {
    let board = mcode_board(&[
        session(1, json!({})),
        mcode_question(1),
        session(2, json!({ "status": "started", "archived": 1 })),
        lock(2, LIVE_TURN),
        mcode_question(2),
        session(3, json!({ "status": "started" })),
        lock(3, DEAD_TURN),
        mcode_question(3),
    ]);
    let states = [1, 2, 3].map(|number| mcode_row(&board, number, &["state", "questionPending"]));
    assert_eq!(states, [json!(["idle", false]), json!(["working", false]), json!(["unknown", false])]);
}

/// One idle session with a question and no turn lock.
fn waits_without_a_lock(live: Option<String>, hooked: Option<String>) -> Value {
    let board = mcode_board_with(&[session(1, json!({})), mcode_question(1)], live, hooked);
    mcode_row(&board, 1, &["state", "reason"])
}

#[test]
fn a_pending_question_waits_without_a_turn_lock_when_a_live_mcode_has_session_in_its_argv() {
    let waiting = json!(["waiting", "The current tool is waiting for an answer."]);
    assert_eq!(waits_without_a_lock(Some(mcode_id(1)), None), waiting);
    assert_eq!(waits_without_a_lock(Some(mcode_id(2)), None)[0], "idle");
}

#[test]
fn a_pending_question_waits_without_a_turn_lock_when_its_hook_record_matches_a_live_mcode() {
    let waiting = json!(["waiting", "The current tool is waiting for an answer."]);
    assert_eq!(waits_without_a_lock(None, Some(mcode_id(1))), waiting);
}

#[test]
fn live_background_commands_and_subagents_count_on_the_root_row_without_their_text() {
    let mode = |mode: &str| {
        let owner = "background-task:4242:instance.uuid";
        json!({ "record_json": json!({ "metadata": { "runtimeOwnerId": owner, "executionMode": mode } }).to_string() })
    };
    let mut rows = vec![session(1, json!({})), session(2, json!({})), session(3, json!({}))];
    rows.extend([
        task(1, "bash", 4242, json!({})),
        task(1, "bash", 4242, json!({ "status": "queued" })),
        task(1, "subagent", 4242, with(&mode("background"), json!({ "status": "stopping" }))),
        task(1, "subagent", 4242, mode("foreground")),
        task(1, "bash", 4343, json!({})),
        task(1, "subagent", 4343, json!({})),
        task(1, "bash", 4242, json!({ "is_deleted": 1 })),
        task(1, "monitor", 4242, json!({})),
        task(1, "bash", 4242, json!({ "record_json": "{bad" })),
        task(2, "subagent", 4242, json!({})),
        task(3, "bash", 4343, json!({})),
    ]);
    rows.extend(
        ["succeeded", "failed", "canceled", "lost"].map(|status| task(1, "bash", 4242, json!({ "status": status }))),
    );
    let board = mcode_board(&rows);
    let counts = [1, 2, 3].map(|number| mcode_row(&board, number, &["backgroundCommands", "backgroundAgents"]));
    assert_eq!(counts, [json!([2, 1]), json!(["absent", 1]), json!(["absent", "absent"])]);
}

#[test]
fn subagent_sessions_nested_under_a_root_count_as_embedded_subagents() {
    let nested = |number, kind: &str, parent, ago: i64| {
        let extra = json!({ "session_kind": kind, "parent_session_id": mcode_id(parent), "updated_at_ms": NOW - ago });
        session(number, extra)
    };
    let board = mcode_board(&[
        session(1, json!({})),
        session(2, json!({})),
        nested(11, "task", 1, 500),
        nested(12, "task", 11, 200),
        nested(13, "task", 12, 700),
        nested(14, "peek", 1, 100),
        nested(15, "cron", 1, 15_000),
        nested(16, "task", 14, 16_000),
    ]);
    assert_eq!(board.threads.len(), 2);
    let counts = [1, 2].map(|number| mcode_row(&board, number, &["subagentCount"]));
    assert_eq!(counts, [json!([3]), json!([0])]);
}
