//! The board rows of `antigravity-data.test.mjs` and `mcode-data.test.mjs`: the loader with the readers of agy and mcode, and made-up processes. The
//! threads that the readers give are in `asb-core`; the tracker of read marks is in a later part. Unix only: the records need a file mode.

use std::collections::HashSet;

use asb_core::agy::rows::AgyReader;
use asb_core::agy::screen::KittyTools;
use asb_core::claude::remote::RemoteReader;
use asb_core::mcode::rows::{McodeReader, McodeTools};
use asb_core::sources::{AppSourceRegistry, RegistryOptions};
use asb_core::sqlite::query_sqlite_json;
use asb_engine::watch_paths::{WatchOptions, source_watch_paths};

use super::stores::{MINUTE, Stores, by_external_id};
use super::*;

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

/// These fields of the row of one session.
fn agy_row(board: &Board, number: usize, names: &[&str]) -> Value {
    by_external_id(board, names).remove(&agy_id(number)).unwrap()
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

const LIVE_TURN: &str = "turn-lease:4242:instance.uuid";
const DEAD_TURN: &str = "turn-lease:4343:instance.uuid";

/// The board of a store with these rows, without a hook record or a live mcode.
fn mcode_board(rows: &[String]) -> Board {
    let mut home = Stores::new(&[("mcode", "mcode")]);
    home.sql("mcode/v2/sqlite/runtime-state.sqlite", &format!("{MCODE_TABLES}{}", rows.concat()));
    let tools = McodeTools {
        platform: Platform::Linux,
        proc_dir: home.at("no-proc"),
        records_dir: home.at("no-records"),
        query: Box::new(|database, sql| query_sqlite_json(database, sql)),
        is_alive: Box::new(|pid| pid == 4242),
        hook_records: Box::new(|()| Vec::new()),
        start_of: Box::new(|_| None),
        live_sessions: Box::new(|()| Some(HashSet::new())),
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
