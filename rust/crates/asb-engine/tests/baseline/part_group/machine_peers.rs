//! The members, without the requests over TLS, which are in `http_client.rs`: the export, its check, the merge with the marks, and
//! the poller.

use asb_core::activity::messages::Machine;
use asb_core::limits::MAX_MEMBER_REPLY_BYTES;
use asb_core::machine_group::{Own, object};
use asb_core::row::key;
use asb_core::thread::Thread;
use asb_engine::board::{BuildOptions, RowState, build_switchboard_dashboard};
use asb_engine::pending::{Mark, PendingTracker};

use super::*;
use crate::part_rows::thread;

const BRIDGE_ID: &str = "18284f68-b2c6-5cca-8fb7-12d5973743f9";

pub fn uuid(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

pub fn local(n: u32) -> String {
    format!("local_{}", uuid(n))
}

/// The row ID of the session on its own machine.
pub fn row_id(n: u32) -> String {
    format!("claude-desktop-code:{}", local(n))
}

/// The row ID of a session of the machine `b` on the machine `a`.
pub fn member_row_id(n: u32) -> String {
    format!("m:{}:{}", id("b"), row_id(n))
}

fn name_of(letter: &str) -> String {
    format!("engine-{letter}")
}

pub fn claude(n: u32, extra: Value) -> Value {
    let base = json!({ "id": row_id(n), "externalId": local(n), "provider": "claude-desktop-code", "source": "claude-desktop-code",
        "title": format!("Task {n}"), "cwd": format!("/work/{n}"), "updatedAtMs": NOW - 1000 });
    with(&base, extra)
}

/// The board of the machine with this letter.
pub fn board(letter: &str, threads: &[Value]) -> Board {
    board_of(Machine { machine_id: id(letter), name: name_of(letter) }, threads, NOW)
}

/// The board of a machine at this time.
pub fn board_of(machine: Machine, threads: &[Value], now_ms: i64) -> Board {
    board_of_threads(machine, threads.iter().map(thread).collect(), now_ms)
}

pub fn board_of_threads(machine: Machine, threads: Vec<Thread>, now_ms: i64) -> Board {
    let options = BuildOptions {
        now_ms: now_ms as f64,
        machine: &machine,
        has_open_code_programs: false,
        rune_scheme: None,
        next_step: &|_| None,
    };
    let threads = threads.into_iter().map(Arc::new).collect();
    build_switchboard_dashboard(&threads, vec![], &options, &mut RowState::default())
}

/// The machine `b` runs session 5; the machine `a` sees it also as a claude.ai remote-cache row and exchanges messages with it.
fn board_b() -> Board {
    let own = json!({ "cliSessionId": uuid(950), "bridgeSessionIds": ["session_Tok"], "lifecycleRunning": true,
        "agentStartedAtMs": NOW - 5000, "agentActivityAtMs": NOW - 1000, "latestLifecycleAtMs": NOW - 1000,
        "incomingMessages": [{ "from": local(1), "atMs": NOW - 20_000 }] });
    let cached = json!({ "id": "claude-desktop-code:session_Other", "externalId": "session_Other", "provider": "claude-desktop-code",
        "source": "claude-remote-cache", "title": "Cached elsewhere", "updatedAtMs": NOW });
    board("b", &[claude(5, own), cached])
}

fn board_a() -> Board {
    let messages = json!([{ "from": uuid(950), "atMs": NOW - 10_000 }, { "from": "unknown-key", "atMs": NOW - 9000 }]);
    let cached = json!({ "id": "claude-desktop-code:session_Tok", "externalId": "session_Tok", "provider": "claude-desktop-code",
        "source": "claude-remote-cache", "title": "B through claude.ai", "updatedAtMs": NOW });
    let last = json!({ "incomingMessages": [{ "from": "bridge:session_Tok", "atMs": NOW - 5000 }] });
    board(
        "a",
        &[claude(1, json!({ "cliSessionId": uuid(901), "incomingMessages": messages })), cached, claude(3, last)],
    )
}

fn export_of(letter: &str, board: &Board) -> LocalExport {
    LocalExport::of(board, Own { machine_id: id(letter), name: name_of(letter) }, NOW as f64)
}

fn body(export: &LocalExport) -> ExportBody {
    export.body(&object([]), |_| String::new())
}

/// The reply of the machine `b` as JSON.
pub fn exported(board: &Board) -> Value {
    js::parse(&body(&export_of("b", board)).body).unwrap()
}

/// `validExport(value, B)`
pub fn received(value: &Value) -> Option<MemberSessions> {
    MemberSessions::read(&value.clone().into(), &id("b"))
}

pub fn good(value: &Value) -> MemberSessions {
    received(value).expect("a good export")
}

pub fn field(row: &MemberRow, name: &str) -> Value {
    row.fields.get(name).cloned().unwrap_or_default()
}

/// The IDs of the rows that pass the check.
pub fn good_ids(value: &Value) -> Vec<String> {
    good(value).rows.iter().map(|row| str(&field(row, key::ID)).to_owned()).collect()
}

/// `mergePeerRows(board, [peerState(value)], A, nowMs)`
pub fn merged_with(mut board: Board, value: &Value, is_online: bool, last_ok_at_ms: i64) -> Board {
    let sessions = good(value);
    let (machine_id, name) = (id("b"), name_of("b"));
    let peer = PeerRows {
        machine_id: &machine_id,
        name: &name,
        is_online,
        last_ok_at_ms: last_ok_at_ms as f64,
        sessions: &sessions,
    };
    merge_peer_rows(&mut board, &[peer], &id("a"), NOW as f64);
    board
}

pub fn merged(board: Board, value: &Value) -> Board {
    merged_with(board, value, true, NOW - 1000)
}

pub fn row<'a>(board: &'a Board, id: &str) -> &'a Row {
    board.threads.iter().find(|row| row.text(key::ID) == id).unwrap_or_else(|| panic!("no row {id}"))
}

fn last(board: &Board) -> &Row {
    board.threads.last().unwrap()
}

/// These fields of a row; `null` for one that the row does not have.
pub fn fields(row: &Row, names: &[&str]) -> Value {
    names.iter().map(|name| row.fields.get(*name).cloned().unwrap_or_default()).collect()
}

/// `[from, to, atMs - nowMs]` of each message.
pub fn messages(board: &Board) -> Value {
    board
        .messages
        .iter()
        .map(|message| json!([message.from, message.to, js::number(message.at_ms - NOW as f64)]))
        .collect()
}

/// `value` with `change` in its row `n`.
pub fn with_row(value: &Value, n: usize, change: Value) -> Value {
    let mut value = value.clone();
    value["rows"][n] = with(&value["rows"][n], change);
    value
}

fn with_rows(value: &Value, more: &[Value]) -> Value {
    let mut value = value.clone();
    value["rows"].as_array_mut().unwrap().extend_from_slice(more);
    value
}

#[test]
fn the_export_has_only_local_rows_with_the_listed_fields_their_keys_and_the_messages_from_other_machines() {
    let export = export_of("b", &board_b());
    let value = exported(&board_b());
    let names: Vec<&String> = value.as_object().unwrap().keys().collect();
    assert_eq!(names, ["api", "machineId", "name", "generatedAtMs", "refreshIntervalMs", "rows", "keys", "incoming"]);
    assert_eq!(
        json!([
            value["api"],
            value["machineId"],
            value["name"],
            value["generatedAtMs"],
            value["refreshIntervalMs"],
            value["rows"].as_array().unwrap().len()
        ]),
        json!([1, id("b"), "engine-b", NOW, 2000, 1])
    );
    let row = &value["rows"][0];
    assert_eq!(
        json!([row["id"], row["state"], row["title"], row["providerLabel"], row["surface"]]),
        json!([row_id(5), "working", "Task 5", "Claude Desktop Code", "app"])
    );
    // Each field passes the check of the receiver, so it is a field of the list.
    assert_eq!(json!(good(&value).rows[0].fields), *row);
    let hidden = ["machineId", "machineName", "remote", "globalId", "remoteCache", "canOpen", "appDeepLink", "pending"];
    assert_eq!(without(row, &hidden), *row);
    let mut keys = vec!["bridge:cse_Tok".to_owned(), "bridge:session_Tok".to_owned(), local(5), uuid(950)];
    keys.sort();
    assert_eq!(value["keys"], json!({ row_id(5): keys }));
    assert_eq!(value["incoming"], json!([{ "to": row_id(5), "from": local(1), "atMs": NOW - 20_000 }]));
    // The tag leaves out the time, so the same rows give the same tag.
    let own = || Own { machine_id: id("b"), name: name_of("b") };
    let tag = |board: &Board, now_ms: i64| body(&LocalExport::of(board, own(), now_ms as f64)).etag;
    assert_eq!(body(&export).etag, tag(&board_b(), NOW + 5));
    assert_ne!(body(&export).etag, tag(&Board::default(), NOW));
    assert_eq!(exported(&Board::default())["keys"], json!({}));
    // Only the last event times of Working rows change: the scan order of the source threads moves, the export tag does not.
    let threads = |child: i64, other: i64| {
        let message = |from: &str| json!([{ "from": from, "atMs": NOW - 3000 }]);
        [
            claude(
                7,
                json!({ "cliSessionId": uuid(970), "lifecycleRunning": true, "agentStartedAtMs": NOW - 9000,
                    "agentActivityAtMs": NOW - 1000, "incomingMessages": message("elsewhere-1") }),
            ),
            claude(
                8,
                json!({ "parentThreadId": row_id(7), "isSubagent": true, "cliSessionId": uuid(980), "updatedAtMs": child }),
            ),
            claude(
                9,
                json!({ "lifecycleRunning": true, "agentStartedAtMs": NOW - 8000, "agentActivityAtMs": NOW - 1000,
                    "updatedAtMs": other, "incomingMessages": message("elsewhere-2") }),
            ),
        ]
    };
    let tag = |threads: [Value; 3]| tag(&board("b", &threads), NOW);
    assert_eq!(tag(threads(NOW - 2000, NOW - 4000)), tag(threads(NOW - 500, NOW - 200)));
}

#[test]
fn the_export_interval_counts_only_the_exported_rows_and_archived_rows_stay_out_with_their_keys_and_messages() {
    let interval = |state: &str| {
        let row = |fields: Value| Row { fields: fields.as_object().unwrap().clone(), ..Row::default() };
        let threads = vec![
            row(json!({ "id": "m:member:row", "remote": true, "state": "working" })),
            row(json!({ "id": "cache", "remoteCache": true, "state": "working" })),
            row(json!({ "id": "local", "state": state })),
        ];
        exported(&Board { threads, ..Board::default() })["refreshIntervalMs"].clone()
    };
    assert_eq!([interval("idle"), interval("working")], [json!(5000), json!(2000)]);
    let message = |from: &str, ago: i64| json!([{ "from": from, "atMs": NOW - ago }]);
    let archived =
        json!({ "archived": true, "cliSessionId": uuid(970), "incomingMessages": message("unknown-key", 3000) });
    let with_archived =
        board("b", &[claude(7, archived), claude(8, json!({ "incomingMessages": message("other-key", 2000) }))]);
    assert!(row(&with_archived, &row_id(7)).flag(key::ARCHIVED));
    let value = exported(&with_archived);
    assert_eq!(good_ids(&value), [row_id(8)]);
    assert_eq!(value["keys"].as_object().unwrap().keys().collect::<Vec<_>>(), [&row_id(8)]);
    assert_eq!(value["incoming"], json!([{ "to": row_id(8), "from": "other-key", "atMs": NOW - 2000 }]));
}

#[test]
fn a_received_export_keeps_only_valid_rows_and_the_listed_fields() {
    let value = exported(&board_b());
    for change in [json!({ "machineId": id("a") }), json!({ "api": 2 }), json!({ "rows": {} })] {
        assert_eq!(received(&with(&value, change.clone())), None, "{change}");
    }
    let more = [
        json!({ "id": "bad", "state": "exploded" }),
        json!({ "title": "no id" }),
        json!({ "id": "retired", "provider": "claude-duet", "state": "waiting" }),
        json!({ "id": "extra", "title": "Extra", "secret": "drop me" }),
    ];
    let mut sent = with(&with_rows(&value, &more), json!({ "refreshIntervalMs": 1 }));
    sent["keys"] = with(&value["keys"], json!({ "extra": [42, "k"], "missing": ["x"] }));
    sent["incoming"]
        .as_array_mut()
        .unwrap()
        .extend([json!({ "to": "missing", "from": "k", "atMs": 1 }), json!({ "to": "extra", "from": "", "atMs": 1 })]);
    let got = good(&sent);
    assert_eq!(good_ids(&sent), [row_id(5), "extra".into()]);
    assert_eq!(json!(got.rows[1].fields), json!({ "id": "extra", "title": "Extra" }));
    assert_eq!((got.refresh_interval_ms, got.incoming.len()), (5000, 1));
    assert_eq!(got.keys.iter().map(|(id, _)| &**id).collect::<Vec<_>>(), [&*row_id(5), "extra"]);
    assert_eq!(got.keys[1].1, ["k"]);
}

#[test]
fn the_export_and_the_merge_pass_the_background_counts_and_a_bad_count_drops_the_row() {
    let codex = json!({ "id": "codex:x", "externalId": uuid(3), "provider": "codex", "title": "Codex", "backgroundCommands": 4,
        "updatedAtMs": NOW });
    let counts = json!({ "backgroundCommands": 2, "backgroundAgents": 1 });
    let value = exported(&board("b", &[claude(1, counts), claude(2, json!({})), codex]));
    let names = ["backgroundCommands", "backgroundAgents"];
    let mut rows: Vec<(String, Value)> = good(&value)
        .rows
        .iter()
        .map(|row| (str(&field(row, "id")).to_owned(), names.map(|name| field(row, name)).into()))
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let none = json!([null, null]);
    assert_eq!(rows, [(row_id(1), json!([2, 1])), (row_id(2), none.clone()), ("codex:x".into(), none)]);
    let bad = [json!(0), json!(-1), json!(1.5), json!("2"), Value::Null];
    let mut bad: Vec<Value> = bad
        .into_iter()
        .enumerate()
        .map(|(n, count)| json!({ "id": format!("bad{n}"), "backgroundCommands": count }))
        .collect();
    bad.push(json!({ "id": "badAgents", "backgroundAgents": 0 }));
    assert_eq!(good_ids(&with_rows(&value, &bad)), good_ids(&value));
    let board = merged(board("a", &[]), &value);
    let with_count: Vec<&Row> = board.threads.iter().filter(|row| row.fields.contains_key(names[0])).collect();
    assert_eq!(with_count.len(), 1);
    assert_eq!(fields(with_count[0], &["id", names[0], names[1]]), json!([member_row_id(1), 2, 1]));
}

#[test]
fn a_long_list_sends_only_its_newest_rows_so_a_member_does_not_drop_the_whole_reply() {
    // Row 1 is the newest, and the row `count` is the oldest. The oldest row has an incoming message from another machine.
    let long = |count: u32, size: usize| {
        let row = |n: u32| {
            let extra = json!({ "title": format!("Task {n} {}", "t".repeat(size)), "cwd": format!("/work/{}/{n}", "d".repeat(size)),
                "updatedAtMs": NOW - 1000 * i64::from(n), "cliSessionId": uuid(9_999 + n) });
            claude(n, extra)
        };
        let mut threads: Vec<Value> = (1..=count).rev().map(row).collect();
        threads[0]["incomingMessages"] = json!([{ "from": "unknown-key", "atMs": NOW - 1000 }]);
        body(&export_of("b", &board("b", &threads))).body
    };
    // What a member reads from the reply: it holds the newest rows 1 to N with their keys.
    let read = |body: &str| {
        assert!(body.len() < MAX_MEMBER_REPLY_BYTES);
        let value = js::parse(body).unwrap();
        let mut ids = good_ids(&value);
        ids.sort();
        assert_eq!(ids, (1..=ids.len() as u32).map(row_id).collect::<Vec<_>>());
        assert_eq!(good(&value).keys.len(), ids.len());
        good(&value)
    };
    // 4400 rows of about 1.2 KB are more than 4 MiB. The message for the oldest row is cut with its row.
    let kept = read(&long(4400, 300));
    assert!((2501..4400).contains(&kept.rows.len()), "{}", kept.rows.len());
    assert_eq!(kept.incoming, []);
    // More than 5000 rows are cut to 5000, also when they are small.
    let short = |n: u32| {
        let fields =
            json!({ "id": row_id(n), "title": "Short", "state": "idle", "updatedAtMs": NOW - 1000 * i64::from(n) });
        Row { fields: fields.as_object().unwrap().clone(), ..Row::default() }
    };
    let ids = good_ids(&exported(&Board { threads: (1..=5300).rev().map(short).collect(), ..Board::default() }));
    assert_eq!((ids.len(), &ids[0], &ids[4999]), (5000, &row_id(5000), &row_id(1)));
    // A list that fits is sent with its incoming messages.
    let small = read(&long(30, 20));
    assert_eq!((small.rows.len(), small.incoming.len()), (30, 1));
}

#[test]
fn the_merge_adds_the_remote_rows_replaces_the_remote_cache_row_and_joins_messages_across_machines() {
    let mut board = board_a();
    assert_eq!(messages(&board), json!([["claude-desktop-code:session_Tok", row_id(3), -5000]]));
    assert_eq!(board.refresh_interval_ms, 5000);
    let sessions = good(&exported(&board_b()));
    let ids = [id("b"), id("a")];
    let peers = [0, 1].map(|index| PeerRows {
        machine_id: &ids[index],
        name: "engine-b",
        is_online: true,
        last_ok_at_ms: (NOW - 1000) as f64,
        sessions: &sessions,
    });
    merge_peer_rows(&mut board, &peers, &id("a"), NOW as f64);
    let threads: Vec<&str> = board.threads.iter().map(|row| row.text(key::ID)).collect();
    let remote_id = member_row_id(5);
    assert_eq!(threads, [row_id(1), row_id(3), remote_id.clone()]);
    let names = [
        "machineId",
        "machineName",
        "remote",
        "globalId",
        "remoteCache",
        "canOpen",
        "appDeepLink",
        "providerLabel",
        "surface",
        "state",
        "externalId",
    ];
    let global_id = format!("{}:{}", id("b"), row_id(5));
    let wanted = json!([
        id("b"),
        "engine-b",
        true,
        global_id,
        false,
        false,
        "",
        "Claude Desktop Code",
        "app",
        "working",
        local(5)
    ]);
    assert_eq!(fields(last(&board), &names), wanted);
    let wanted =
        json!([[row_id(1), remote_id, -20_000], [remote_id, row_id(1), -10_000], [remote_id, row_id(3), -5000]]);
    assert_eq!(messages(&board), wanted);
    assert_eq!(board.refresh_interval_ms, 2000);
}

#[test]
fn members_export_their_scope_tag_and_the_observer_makes_the_full_reference_from_the_pinned_member_only() {
    let tag = "f".repeat(32);
    let mut tagged = board_b();
    for row in &mut tagged.threads {
        row.set(key::SOURCE_ID, "claude-desktop-code");
        row.set(key::REFERENCE_SCOPE, tag.clone());
        row.set(key::REFERENCE, "asb:1/must/not/go");
        row.set(key::REFERENCE_UNAVAILABLE, "x");
        row.set(key::SESSION_REFERENCE, "x/y");
    }
    let value = exported(&tagged);
    let sent = &value["rows"][0];
    assert_eq!(json!([sent["referenceScope"], sent["referenceUnavailable"]]), json!([tag, "x"]));
    assert_eq!(without(sent, &["reference", "sessionReference"]), *sent);
    // An invalid tag drops the row; a member-sent reference and machine ID are ignored.
    for scope in [json!("F".repeat(32)), json!("f".repeat(31)), json!(42), json!("")] {
        assert_eq!(good(&with_row(&value, 0, json!({ "referenceScope": scope }))).rows, []);
    }
    let of_other = format!("asb:1/{}/x/{tag}/claude-local:{}", id("a"), local(9));
    let hostile = json!({ "reference": of_other, "machineId": id("a"), "machineName": "spoofed" });
    let reference = format!("asb:1/{}/claude-desktop-code/{tag}/claude-local:{}", id("b"), local(5));
    let names = ["reference", "machineId", "machineName", "referenceScope", "referenceUnavailable"];
    assert_eq!(
        fields(last(&merged(board_a(), &with_row(&value, 0, hostile))), &names),
        json!([reference, id("b"), "engine-b", null, null])
    );
    // A member can have no tag for a source: its rows stay, with no full reference.
    let code = |value: &Value| {
        let board = merged(board_a(), value);
        fields(last(&board), &["id", "reference", "referenceUnavailable"])
    };
    assert_eq!(code(&exported(&board_b())), json!([member_row_id(5), null, "unknown-source"]));
    let bad = with_row(&value, 0, json!({ "externalId": "not-an-id" }));
    assert_eq!(code(&bad)[2], "invalid-app-id");
    // A member-sent code only blocks: with no tag, only `ambiguous-source` replaces `unknown-source`.
    let mut untagged = value.clone();
    untagged["rows"][0] = without(sent, &["referenceScope"]);
    let of_code = |value: &Value, sent: &str| code(&with_row(value, 0, json!({ "referenceUnavailable": sent })));
    assert_eq!(of_code(&untagged, "ambiguous-source"), json!([member_row_id(5), null, "ambiguous-source"]));
    for sent in ["invalid-app-id", "no-machine-identity", "x"] {
        assert_eq!(of_code(&untagged, sent)[2], "unknown-source", "{sent}");
    }
    // With a tag and a valid ID, the observer makes its own reference and drops the member code.
    assert_eq!(of_code(&value, "ambiguous-source"), json!([member_row_id(5), reference, null]));
}

#[test]
fn member_rows_get_the_checked_short_reference_with_the_provider_host_and_none_for_an_invalid_id() {
    let value = exported(&board_b());
    let of = |value: &Value| last(&merged(board_a(), value)).fields.get(key::SESSION_REFERENCE).cloned();
    assert_eq!(of(&value), Some(json!(row_id(5).replace(':', "/"))));
    for external_id in ["not-an-id".to_owned(), format!("{}\n", local(5))] {
        assert_eq!(of(&with_row(&value, 0, json!({ "externalId": external_id }))), None, "{external_id:?}");
    }
}

#[test]
fn an_offline_member_gives_unknown_rows_with_the_note_and_its_rows_leave_after_10_minutes() {
    let value = exported(&board_b());
    let offline = merged_with(board_a(), &value, false, NOW - 599_000);
    let names = ["state", "reason", "workingSinceMs"];
    assert_eq!(fields(last(&offline), &names), json!(["unknown", "engine-b is not reachable.", 0]));
    // The tracker and the sounds keep their last values for this row; an online member's row has no such mark.
    assert!(last(&offline).hidden.offline_member);
    assert!(!last(&merged(board_a(), &value)).hidden.offline_member);
    assert_eq!(offline.refresh_interval_ms, 5000);
    let gone = merged_with(board_a(), &value, false, NOW - 600_000);
    assert_eq!(gone.threads.iter().map(|row| row.flag(key::REMOTE)).collect::<Vec<_>>(), [false; 3]);
    assert!(gone.threads.iter().any(|row| row.flag(key::REMOTE_CACHE)));
    // A member that never answered adds nothing.
    assert_eq!(merged_with(board_a(), &value, true, 0).threads.len(), 3);
}

/// A Claude question wait that started at this time.
fn asking(n: u32, at_ms: i64) -> Value {
    claude(
        n,
        json!({ "lifecycleRunning": true, "agentActivityAtMs": at_ms, "awaitingPermission": true, "pendingToolCount": 1,
            "pendingTools": [{ "tool": "AskUserQuestion" }], "pendingToolAtMs": at_ms, "awaitingUserInput": true,
            "latestUserQuestionAtMs": at_ms }),
    )
}

/// A Claude permission wait that started at this time.
fn requesting(at_ms: i64) -> Value {
    claude(
        1,
        json!({ "lifecycleRunning": true, "agentActivityAtMs": at_ms, "awaitingPermission": true, "pendingToolCount": 1,
            "pendingTools": [{ "tool": "Bash" }], "pendingToolAtMs": at_ms }),
    )
}

/// The time field `name` goes only with an open request, and is not a field of a merged row.
fn sends_the_time(name: &str, open: &str, thread: Value, time_of: fn(&Row) -> f64) {
    let value = exported(&board("b", &[thread, claude(2, json!({}))]));
    let of = |n: u32| {
        let rows = value["rows"].as_array().unwrap();
        rows.iter().find(|row| row["id"] == *row_id(n)).unwrap()
    };
    assert_eq!((&of(1)[open], &of(1)[name], of(2).get(name)), (&json!(true), &json!(NOW - 2000), None));
    // The receiver drops a row whose time is not a number.
    let more = with_rows(&value, &[json!({ "id": "text", "title": "Text", name: "5" })]);
    assert_eq!(good_ids(&more), good_ids(&value));
    let board = merged(board("a", &[]), &value);
    assert!(!board.to_json().contains(name));
    assert_eq!([1, 2].map(|n| time_of(row(&board, &member_row_id(n)))), [(NOW - 2000) as f64, 0.0]);
}

#[test]
fn the_export_sends_the_time_of_an_open_question_only_and_the_merge_keeps_it_out_of_the_row_fields() {
    sends_the_time("questionAtMs", "questionPending", asking(1, NOW - 2000), |row| row.hidden.question_at_ms);
    // A wait older than six hours is no open question, so it sends no time.
    let old = exported(&board("b", &[asking(3, NOW - 7 * 60 * 60 * 1000)]));
    let old = &old["rows"][0];
    assert_eq!((&old["questionPending"], old.get("questionAtMs")), (&json!(false), None));
}

pub fn tracker() -> PendingTracker {
    PendingTracker::new("", Arc::new(|| NOW))
}

/// The row of the first session of the machine `b` on the machine `a`, after the tracker saw it. `dropped` are fields that the member does not send.
async fn observed(tracker: &PendingTracker, thread: Value, dropped: &[&str]) -> Row {
    let mut value = exported(&board("b", &[thread]));
    value["rows"][0] = without(&value["rows"][0], dropped);
    let mut board = merged(board("a", &[]), &value);
    tracker.observe(&mut board, None).await;
    row(&board, &member_row_id(1)).clone()
}

const MUTED: Mark = Mark::Mute { until_ms: Some(0.0) };

#[test]
fn a_member_question_after_read_gets_attention_again_and_one_asked_during_a_mute_gets_through() {
    const ATTENTION: [&str; 3] = ["muted", "questionAttention", "pending"];
    async fn steps(dropped: &[&str]) -> (PendingTracker, Row) {
        let tracker = tracker();
        let row = observed(&tracker, asking(1, NOW - 60_000), dropped).await;
        assert_eq!(fields(&row, &ATTENTION[1..]), json!([true, true]));
        tracker.mark(&row, Mark::Read, NOW as f64).unwrap();
        assert!(!observed(&tracker, asking(1, NOW - 60_000), dropped).await.flag("questionAttention"));
        assert!(!observed(&tracker, claude(1, json!({})), dropped).await.flag("questionPending"));
        let row = observed(&tracker, asking(1, NOW - 30_000), dropped).await;
        (tracker, row)
    }
    run(async {
        let (tracker, second) = steps(&[]).await;
        assert_eq!(fields(&second, &["questionAttention", "pendingSource"]), json!([true, "user-question"]));
        tracker.mark(&second, Mark::Read, NOW as f64).unwrap();
        tracker.mark(&second, MUTED, (NOW - 20_000) as f64).unwrap();
        observed(&tracker, claude(1, json!({})), &[]).await;
        let third = observed(&tracker, asking(1, NOW - 10_000), &[]).await;
        assert_eq!(fields(&third, &ATTENTION), json!([true, true, true]));
        // The same question with the mute started after it stays hidden.
        tracker.mark(&third, Mark::Mute { until_ms: None }, NOW as f64).unwrap();
        tracker.mark(&third, MUTED, (NOW - 5_000) as f64).unwrap();
        let hidden = observed(&tracker, asking(1, NOW - 10_000), &[]).await;
        assert_eq!(fields(&hidden, &ATTENTION), json!([true, false, false]));
        // With no time, its second question gets no attention.
        assert!(!steps(&["questionAtMs"]).await.1.flag("questionAttention"));
    });
}

#[test]
fn the_export_sends_the_time_of_an_open_permission_request_and_one_made_during_a_mute_gets_through() {
    sends_the_time("actionAtMs", "actionRequired", requesting(NOW - 2000), |row| row.hidden.action_at_ms);
    run(async {
        for (requested_at_ms, dropped, is_shown) in [
            (NOW - 10_000, vec![], true),
            (NOW - 30_000, vec![], false),
            // With no time.
            (NOW - 10_000, vec!["actionAtMs"], false),
        ] {
            let tracker = tracker();
            let idle = observed(&tracker, claude(1, json!({})), &dropped).await;
            tracker.mark(&idle, MUTED, (NOW - 20_000) as f64).unwrap();
            let row = observed(&tracker, requesting(requested_at_ms), &dropped).await;
            assert_eq!(
                fields(&row, &["muted", "actionAttention", "pending", "pendingSource"]),
                json!([true, is_shown, is_shown, if is_shown { "user-action" } else { "" }])
            );
        }
    });
}

#[test]
fn a_row_with_a_question_and_a_permission_wait_sends_both_times_and_a_mute_judges_each_kind_by_its_own_time() {
    // One session asks a question and waits for a permission (past its grace).
    let both = |question_at_ms: i64, action_at_ms: i64| {
        let last_at_ms = question_at_ms.max(action_at_ms);
        claude(
            1,
            json!({ "lifecycleRunning": true, "agentActivityAtMs": last_at_ms, "awaitingPermission": true, "@permission": true,
                "permissionAtMs": action_at_ms, "pendingToolAtMs": last_at_ms, "pendingToolCount": 1,
                "pendingTools": [{ "tool": "AskUserQuestion", "signalAtMs": question_at_ms }], "awaitingUserInput": true,
                "latestUserQuestionAtMs": question_at_ms }),
        )
    };
    let sent = |thread: Value| {
        let row = &exported(&board("b", &[thread]))["rows"][0];
        json!([row["questionPending"], row["actionRequired"], row["questionAtMs"], row["actionAtMs"]])
    };
    assert_eq!(sent(both(NOW - 3000, NOW - 2000)), json!([true, true, NOW - 3000, NOW - 2000]));
    // The newer question does not move the time of the older permission wait.
    assert_eq!(sent(both(NOW - 1000, NOW - 2000))[3], NOW - 2000);
    async fn local(tracker: &PendingTracker, thread: Value) -> Row {
        let mut board = board("b", &[thread]);
        tracker.observe(&mut board, None).await;
        board.threads.remove(0)
    }
    run(async {
        for is_member in [false, true] {
            let observe = async |tracker: &PendingTracker, thread: Value| {
                if is_member { observed(tracker, thread, &[]).await } else { local(tracker, thread).await }
            };
            // Muted at -20 s: an approval after the mute next to an older question shows only the approval, and the reverse only the question.
            for (question_at_ms, action_at_ms, question, action) in
                [(NOW - 30_000, NOW - 10_000, false, true), (NOW - 10_000, NOW - 30_000, true, false)]
            {
                let tracker = tracker();
                let idle = observe(&tracker, claude(1, json!({}))).await;
                tracker.mark(&idle, MUTED, (NOW - 20_000) as f64).unwrap();
                let row = observe(&tracker, both(question_at_ms, action_at_ms)).await;
                let names = [
                    "muted",
                    "state",
                    "questionPending",
                    "actionRequired",
                    "questionAttention",
                    "actionAttention",
                    "pendingSource",
                ];
                let source = if action { "user-action" } else { "user-question" };
                assert_eq!(
                    fields(&row, &names),
                    json!([true, "waiting", true, true, question, action, source]),
                    "{is_member} {question_at_ms} {action_at_ms}"
                );
            }
        }
    });
}

fn peer(addresses: Value) -> PeerMember {
    PeerMember {
        machine_id: id("b"),
        name: name_of("b"),
        fingerprint: pin("b"),
        addresses: addresses.into(),
        port: 4630,
        version: None,
        can_update: false,
        update: Default::default(),
    }
}

/// A poller of the machine `b` with the client and the timers of this world.
fn poller_of(world: &World, change: impl FnOnce(&mut PollerOptions)) -> Poller {
    let tls = GroupTls { fingerprint: pin("a"), client: Err("no key".into()) };
    let clock = world.clock.clone();
    let mut options = PollerOptions {
        now: Arc::new(move || clock.load(Ordering::Relaxed)),
        timers: world.timers.clone(),
        ..PollerOptions::new(peer(json!([lan("10.0.0.2")])), world.client.clone(), tls, valid_peer_address)
    };
    change(&mut options);
    Poller::new(options)
}

#[test]
fn a_410_from_the_member_calls_on_removed_one_time_and_stops_all_polls() {
    run(async {
        let world = World::new();
        world.client.answers(|_| Some(reply(410, json!({ "error": "This machine was removed from the group." }))));
        let removed = Rc::new(Cell::new(0));
        let count = removed.clone();
        let poller = poller_of(&world, |options| {
            options.on_removed = Box::new(move || count.set(count.get() + 1));
        });
        poller.start();
        settle().await;
        let mut paths = world.client.paths();
        paths.sort();
        assert_eq!((removed.get(), paths), (1, vec!["/peer/v1/hello".to_owned(), "/peer/v1/sessions".to_owned()]));
        assert_eq!(world.timers.delays(), [0; 0]);
        // `closePeerAgents` runs at the stop.
        assert_eq!(*world.client.closed.borrow(), [pin("b")]);
    });
}

#[test]
fn the_poller_backs_off_after_failures_goes_offline_after_3_and_comes_back_after_one_good_reply() {
    run(async {
        let world = World::new();
        let export = exported(&board_b());
        let answers: Rc<RefCell<Vec<Option<ClientReply>>>> = Rc::default();
        let next = answers.clone();
        world.client.answers(move |call| match &*call.path {
            "/peer/v1/hello" => {
                let body = json!({ "machineId": id("b"), "addresses": [lan("10.0.0.3")], "port": 4700 });
                Some(ClientReply { address: "10.0.0.2".into(), ..reply(200, body) })
            }
            "/peer/v1/group" => Some(reply(200, json!({ "groupId": "g" }))),
            _ => next.borrow_mut().remove(0),
        });
        let sends = |answer: Option<(u16, &str, Value)>| {
            let answer = answer.map(|(status, etag, body)| ClientReply { etag: etag.into(), ..reply(status, body) });
            answers.borrow_mut().push(answer);
        };
        let (changes, groups) = (Rc::new(Cell::new(0)), Rc::new(RefCell::new(Vec::new())));
        let poller = poller_of(&world, |options| {
            let (changes, groups) = (changes.clone(), groups.clone());
            options.on_change = Box::new(move || changes.set(changes.get() + 1));
            options.on_group = Box::new(move |group| {
                groups.borrow_mut().push(group.to_value());
                Box::pin(async {})
            });
        });
        let row_count = |poller: &Poller| poller.state().sessions.as_ref().map(|sessions| sessions.rows.len());
        sends(Some((200, "\"e1\"", export.clone())));
        poller.start();
        settle().await;
        {
            let state = poller.state();
            assert_eq!((state.is_online, state.last_ok_at_ms, changes.get()), (true, NOW, 1));
            assert_eq!((state.member.addresses.to_value(), state.member.port), (json!([lan("10.0.0.3")]), 4700));
            assert_eq!(state.last_address, "10.0.0.2");
        }
        assert_eq!(row_count(&poller), Some(1));
        let mut delays = world.timers.delays();
        delays.sort_unstable();
        assert_eq!(delays, [2000, 30_000, 60_000]);
        // 304 keeps the rows and sends the tag; no change.
        sends(Some((304, "\"e1\"", Value::Null)));
        world.advance(2000);
        world.timers.fire(2000).await;
        assert_eq!(world.client.calls.borrow().last().unwrap().etag, "\"e1\"");
        assert_eq!((changes.get(), poller.state().last_ok_at_ms), (1, NOW + 2000));
        for (delay_ms, is_online) in [(5000, true), (10_000, true), (30_000, false), (30_000, false)] {
            sends(None);
            world.timers.fire_newest().await;
            assert_eq!((poller.state().is_online, *world.timers.delays().last().unwrap()), (is_online, delay_ms));
        }
        assert_eq!((changes.get(), &*poller.state().error), (2, "ECONNREFUSED"));
        sends(Some((200, "\"e2\"", with(&export, json!({ "refreshIntervalMs": 5000 })))));
        world.timers.fire_newest().await;
        assert_eq!((poller.state().is_online, changes.get(), &*poller.state().error), (true, 3, ""));
        assert_eq!(*world.timers.delays().last().unwrap(), 5000);
        // An invalid export counts as a failed poll.
        sends(Some((200, "\"e3\"", json!({ "api": 1 }))));
        world.timers.fire_newest().await;
        assert_eq!((&*poller.state().error, row_count(&poller)), ("invalid-reply", Some(1)));
        assert_eq!(*world.timers.delays().last().unwrap(), 5000);
        world.timers.fire(30_000).await;
        assert_eq!(*groups.borrow(), [json!({ "groupId": "g" })]);
        poller.stop();
        assert_eq!(world.timers.delays(), [0; 0]);
    });
}

#[test]
fn member_text_with_a_lone_surrogate_comes_out_well_formed() {
    let export = js::stringify(&exported(&board("b", &[claude(1, json!({ "title": "Task ?" }))])));
    let value = js::parse_lossless(&export.replace("Task ?", "Task \\ud83d")).unwrap();
    let row = MemberSessions::read(&value, &id("b")).unwrap().rows.remove(0);
    assert_eq!(field(&row, key::TITLE), "Task \u{fffd}");
}

#[test]
fn a_member_row_keeps_in_terminal_only_as_true() {
    let row = |extra: Value| {
        let base = json!({ "id": "ses_peer", "externalId": "ses_peer", "provider": "opencode", "title": "Peer TUI", "updatedAtMs": NOW });
        exported(&board("b", &[with(&base, extra)]))
    };
    for name in ["inTerminal", "multiAgentModeIsOn"] {
        let value = row(json!({ name: true }));
        assert_eq!(value["rows"][0][name], true);
        assert_eq!(field(&good(&value).rows[0], name), true);
        assert_eq!(row(json!({}))["rows"][0].get(name), None);
        for bad in [json!(false), json!(1), json!("true")] {
            assert_eq!(good(&with_row(&value, 0, json!({ name: bad }))).rows, [], "{name} {bad}");
        }
    }
}

#[test]
fn a_member_opencode_bridge_key_resolves_a_message_to_a_local_claude_row() {
    let id = "ses_asbTestOpenCode01";
    let session = json!({ "id": id, "externalId": id, "provider": "opencode", "title": "Synthetic OpenCode", "updatedAtMs": NOW });
    let value = exported(&board("b", &[session]));
    assert_eq!(value["keys"][id], json!([BRIDGE_ID, id]));
    let incoming = json!({ "incomingMessages": [{ "from": BRIDGE_ID, "atMs": NOW - 1000 }] });
    let own = board("a", &[claude(1, incoming)]);
    assert_eq!(messages(&own), json!([]));
    let from = format!("m:{}:{id}", super::id("b"));
    assert_eq!(messages(&merged(own, &value)), json!([[from, row_id(1), -1000]]));
}

#[test]
fn the_member_keys_stay_private_and_change_no_local_export() {
    let before = body(&export_of("a", &board_a()));
    let value = exported(&board_b());
    let board = merged(board_a(), &value);
    let keys = board.hidden.member_message_keys.as_ref().unwrap();
    let keys: Vec<Value> = keys.iter().map(|(id, keys)| json!([id, keys])).collect();
    assert_eq!(keys, [json!([member_row_id(5), value["keys"][row_id(5)]])]);
    assert_eq!(body(&export_of("a", &board)), before);
    assert!(!board.to_json().contains(&uuid(950)));
}

/// A poller whose member gives this hello; the other routes fail.
fn with_hello(world: &World, first: Value) -> (Poller, Rc<RefCell<Value>>) {
    let hello = Rc::new(RefCell::new(first));
    let next = hello.clone();
    world.client.answers(move |call| {
        Some(if call.path == "/peer/v1/hello" { reply(200, next.borrow().clone()) } else { reply(500, json!({})) })
    });
    let poller = poller_of(world, |options| options.address_ok = |_, _| false);
    (poller, hello)
}

#[test]
fn the_hello_of_the_member_sets_its_asb_version_in_memory_and_a_bad_value_sets_an_empty_one() {
    run(async {
        let world = World::new();
        let (poller, hello) = with_hello(&world, json!({ "machineId": id("b"), "asbVersion": "1.12.0", "port": 1 }));
        poller.start();
        settle().await;
        // The address and port checks fail, and the version is still set.
        assert_eq!((&*poller.state().member.known_version().version, poller.state().member.port), ("1.12.0", 4630));
        let long = format!("1.12.0-{}", "a".repeat(34));
        for (machine_id, sent, wanted) in [
            ("other-machine".to_owned(), json!("9.9.9"), "1.12.0"),
            (id("b"), json!(112), ""),
            (id("b"), json!("1.12.0"), "1.12.0"),
            (id("b"), json!(long), ""),
            (id("b"), json!("1.12.1-rc.1"), "1.12.1-rc.1"),
            (id("b"), json!("1.12"), ""),
        ] {
            hello.replace(json!({ "machineId": machine_id, "asbVersion": sent }));
            world.timers.fire(60_000).await;
            assert_eq!(poller.state().member.known_version().version, wanted, "{sent}");
        }
        poller.stop();
    });
}

#[test]
fn a_hello_keeps_valid_builds_in_memory_and_clears_invalid_or_missing_build_fields() {
    const MAX_SAFE: i64 = 9_007_199_254_740_991;
    run(async {
        let world = World::new();
        let build = |letter: &str| letter.repeat(40);
        let of = |build: Value, at_ms: Value| json!({ "machineId": id("b"), "asbBuild": build, "asbBuildAtMs": at_ms });
        let at_ms = 1_762_344_344_000;
        let (poller, hello) = with_hello(&world, of(json!(build("a")), json!(at_ms)));
        let got = |poller: &Poller| {
            let version = poller.state().member.known_version();
            (version.build, version.build_at_ms)
        };
        poller.start();
        settle().await;
        assert_eq!(got(&poller), (build("a"), at_ms));
        hello.replace(json!({ "machineId": "other-machine" }));
        world.timers.fire(60_000).await;
        assert_eq!(got(&poller), (build("a"), at_ms));
        for bad in [
            json!({ "machineId": id("b") }),
            of(json!("A".repeat(40)), json!(-1)),
            of(json!("a".repeat(39)), json!(1.5)),
            of(json!("a".repeat(41)), json!(MAX_SAFE + 1)),
            of(json!(42), json!("1")),
            of(json!(format!("{}\n", build("a"))), json!(0)),
            of(json!("not-a-build"), Value::Null),
        ] {
            hello.replace(bad.clone());
            world.timers.fire(60_000).await;
            assert_eq!(got(&poller), (String::new(), 0), "{bad}");
        }
        hello.replace(of(json!(build("b")), json!(MAX_SAFE)));
        world.timers.fire(60_000).await;
        assert_eq!(got(&poller), (build("b"), MAX_SAFE));
        poller.stop();
    });
}

#[test]
fn a_merged_member_row_keeps_its_local_drawer_timer_across_exports() {
    run(async {
        let tracker = tracker();
        let names = ["remote", "drawer", "drawerUntilMs"];
        let row = observed(&tracker, asking(1, NOW - 1000), &[]).await;
        assert_eq!(fields(&row, &names), json!([true, false, 0]));
        let until_ms = NOW + 3_600_000;
        tracker.mark(&row, Mark::Drawer { until_ms: Some(until_ms as f64) }, NOW as f64).unwrap();
        let next = observed(&tracker, asking(1, NOW - 1000), &[]).await;
        assert_eq!(fields(&next, &["drawer", "drawerUntilMs", "pending"]), json!([true, until_ms, false]));
    });
}
