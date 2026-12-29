//! `test/switchboard.test.mjs`: "a scan with kept rows gives the JSON and the hidden fields of a full build, over 60 follow-up scans".

use std::collections::BTreeMap;

use super::*;

/// 2026-10-27T10:00:00Z
const START: i64 = 1_793_095_200_000;
const MINUTE: i64 = 60_000;

fn uuid(index: usize) -> String {
    format!("00000000-0000-4000-8000-{index:012}")
}

fn desktop_id(index: usize) -> String {
    format!("claude-desktop-code:local_{}", uuid(index))
}

fn source_fields() -> Value {
    json!({
        "sourceId": "claude-made-up", "sourceLabel": "Claude made-up", "sourceName": "claude-made-up", "sourceNumber": 2,
        "sourceCount": 2, "sourceColor": "#336699", "sourceShowMarker": true, "sourceCanOpen": true,
        "sourceDataDir": "/made-up/claude",
    })
}

fn desktop(index: usize, extra: Value) -> Value {
    let fields = json!({
        "id": desktop_id(index), "externalId": format!("local_{}", uuid(index)), "provider": "claude-desktop-code",
        "source": "claude-desktop-code", "title": format!("Made-up desktop {index}"), "cwd": format!("/made-up/p{index}"),
        "cliSessionId": uuid(100 + index), "createdAtMs": START - 2 * HOUR,
    });
    with(&with(&fields, source_fields()), extra)
}

fn ended(at_ms: i64) -> Value {
    json!({
        "lifecycleRunning": false, "latestLifecycleKind": "task_complete", "latestLifecycleAtMs": at_ms, "updatedAtMs": at_ms,
    })
}

/// Made-up threads as the loaders give them, by ID.
struct World(Vec<Value>);

impl World {
    fn new() -> Self {
        let mut threads = Vec::new();
        for index in 0..3 {
            let start = START - MINUTE * (index as i64 + 1);
            threads.push(desktop(
                index,
                json!({
                    "lifecycleRunning": true, "agentStartedAtMs": start, "agentActivityAtMs": START - 1_000,
                    "latestLifecycleAtMs": start, "latestLifecycleKind": "task_started", "updatedAtMs": START - 1_000,
                }),
            ));
        }
        for index in 3..12 {
            let at_ms = START - index as i64 * 600_000;
            let message = json!([{ "from": uuid(100), "atMs": START - 30_000 }]);
            let times =
                json!({ "latestAgentFinalAtMs": at_ms, "latestTaskEndedAtMs": at_ms, "incomingMessages": message });
            threads.push(desktop(index, with(&ended(at_ms), times)));
        }
        // A blocking question and a desktop request with no lifecycle: both near the end of their six-hour windows.
        let asked = START - 6 * HOUR + 30 * MINUTE;
        threads.push(desktop(12, json!({
            "userQuestionBlocking": true, "latestBlockingQuestionAtMs": asked, "awaitingUserInput": true,
            "latestUserQuestionAtMs": asked, "pendingTools": [{ "tool": "AskUserQuestion", "signalAtMs": asked }],
            "pendingToolCount": 1, "pendingToolAtMs": asked, "lifecycleRunning": true, "agentActivityAtMs": START - 1_000,
            "agentStartedAtMs": START - 6 * HOUR, "latestLifecycleAtMs": START - 6 * HOUR, "updatedAtMs": START - 1_000,
        })));
        threads.push(desktop(
            13,
            json!({
                "latestUserMessageAtMs": START - 5 * HOUR, "latestAgentFinalAtMs": START - 330 * MINUTE,
                "transcriptActivityAtMs": START - 5 * HOUR, "updatedAtMs": START - 5 * HOUR,
            }),
        ));
        // Usage limits that reset in 30 min and in 8 h 52 min (the clock goes back over this one), and an approval that waits its grace. Their rows change
        // only with the time.
        for (index, reset) in [(14, 30 * MINUTE), (16, 8 * HOUR + 52 * MINUTE)] {
            threads.push(desktop(index, with(&ended(START - 2 * HOUR), json!({ "limitResetsAtMs": START + reset }))));
        }
        threads.push(desktop(15, json!({
            "lifecycleRunning": true, "agentActivityAtMs": START - 3_000, "agentStartedAtMs": START - 9_000,
            "latestLifecycleAtMs": START - 9_000, "approvalCheckAtMs": START + 5_000, "childEndGraceAtMs": START + 7_000,
            "updatedAtMs": START - 3_000,
        })));
        for index in 200..203 {
            let fields = json!({
                "id": format!("cli:{}", uuid(index)), "externalId": uuid(index), "provider": "claude-desktop-code",
                "source": "claude-cli", "surface": "cli", "title": format!("Made-up CLI {index}"), "cwd": "/made-up/cli",
                "cliSessionId": uuid(index), "cliSharedSource": index == 202,
            });
            threads.push(with(&with(&fields, ended(START - HOUR)), source_fields()));
        }
        // A remote cache observation 45 min ahead of the clock: it counts once it is less than 5 min ahead (at scan 10).
        threads.push(json!({
            "id": "claude-desktop-code:session_made-up", "externalId": "session_made-up", "provider": "claude-desktop-code",
            "source": "claude-remote-cache", "title": "Made-up remote", "projectName": "remote",
            "remoteObservedAtMs": START + 45 * MINUTE, "remoteEnvironmentKind": "anthropic_cloud",
            "remoteSessionStatus": "active", "remoteWorkerStatus": "idle", "remoteConnectionStatus": "connected",
            "updatedAtMs": START - 2 * HOUR,
        }));
        // A Codex task with two running children, and idle Codex tasks.
        let codex = |index: usize, source: &str, extra| {
            let fields = json!({
                "id": uuid(index), "provider": "codex", "source": source, "title": format!("Made-up Codex {index}"),
                "cwd": "/made-up/codex",
            });
            with(&fields, extra)
        };
        threads.push(codex(300, "vscode", ended(START - 2 * MINUTE)));
        for index in [301, 302] {
            threads.push(codex(index, "vscode", json!({
                "isSubagent": true, "parentThreadId": uuid(300), "lifecycleRunning": true, "agentStartedAtMs": START - 100_000,
                "agentActivityAtMs": START - 2_000, "latestLifecycleAtMs": START - 100_000,
                "latestTaskStartedAtMs": START - 100_000, "updatedAtMs": START - 2_000,
            })));
        }
        for index in 0..20 {
            let kind = if index % 5 == 0 { "turn_aborted" } else { "task_complete" };
            let source = if index % 4 == 0 { "cli" } else { "vscode" };
            let end = with(&ended(START - index as i64 * 15 * MINUTE), json!({ "latestLifecycleKind": kind }));
            threads.push(codex(400 + index, source, end));
        }
        Self(threads)
    }

    fn change(&mut self, id: &str, extra: Value) {
        let thread = self.0.iter_mut().find(|thread| thread["id"] == id).unwrap();
        *thread = with(thread, extra);
    }

    fn at_scan(&mut self, scan: usize, now_ms: i64) {
        // One working session writes a line at each scan.
        let writer = desktop_id(scan % 3);
        if self.0.iter().any(|thread| thread["id"] == writer && thread["lifecycleRunning"] == true) {
            self.change(&writer, json!({ "agentActivityAtMs": now_ms - 500, "updatedAtMs": now_ms - 500 }));
        }
        let ended = with(&ended(now_ms - 100), json!({ "latestTaskEndedAtMs": now_ms - 100 }));
        match scan {
            20 => self.0.push(desktop(50, json!({
                "id": "claude-desktop-code:local_new", "lifecycleRunning": true, "agentStartedAtMs": now_ms - 1_000,
                "agentActivityAtMs": now_ms - 500, "latestLifecycleAtMs": now_ms - 1_000, "updatedAtMs": now_ms - 500,
            }))),
            30 => self.change(&desktop_id(0), with(&ended, json!({ "latestAgentFinalAtMs": now_ms - 100 }))),
            35 => self.change(&uuid(301), ended),
            40 => self.0.retain(|thread| thread["id"] != format!("cli:{}", uuid(200))),
            _ => {}
        }
    }
}

#[test]
fn a_scan_with_kept_rows_gives_the_rows_of_a_full_build_over_60_follow_up_scans() {
    let mut world = World::new();
    let steps = BTreeMap::from([(10, 50 * MINUTE), (25, 61 * MINUTE), (45, 7 * HOUR), (55, -HOUR)]);
    let (mut kept, mut full) = (RowState::default(), RowState::default());
    let mut now_ms = START;
    let mut states = Vec::new();
    for scan in 0..60 {
        now_ms += steps.get(&scan).unwrap_or(&2_000);
        world.at_scan(scan, now_ms);
        let name = if scan < 50 { "made-up" } else { "made-up-renamed" };
        let machine = Machine { machine_id: MACHINE.to_owned(), name: name.to_owned() };
        let threads = threads_of(&Value::Array(world.0.clone()));
        let build =
            |state: &mut RowState| build_switchboard_dashboard(&threads, vec![], &options(&machine, now_ms), state);
        let mut fast = build(&mut kept);
        full.forget_rows();
        let slow = build(&mut full);
        assert_eq!(fast.to_json(), slow.to_json(), "scan {scan}");
        assert_eq!(fast.threads, slow.threads, "scan {scan}");
        let hidden = |board: &Board| {
            let keys = board.hidden.message_keys.keys_by_row.iter().map(|(id, keys)| (id.to_owned(), keys.to_vec()));
            (board.hidden.next_status_check_at_ms, keys.collect::<Vec<_>>())
        };
        assert_eq!(hidden(&fast), hidden(&slow), "scan {scan}");
        let state = |id: &str| find(&slow, id).text(key::STATE).to_owned();
        let limit = |index| find(&slow, &desktop_id(index)).ms(key::LIMIT_RESETS_AT_MS) > 0.0;
        let remote = state("claude-desktop-code:session_made-up");
        states.push(json!([
            state(&desktop_id(12)),
            state(&desktop_id(13)),
            limit(14),
            limit(16),
            state(&uuid(300)),
            remote
        ]));
        // The engine changes its rows in place; the kept rows must not get these changes.
        for row in &mut fast.threads {
            row.set(key::PINNED, true);
            row.set(key::TITLE, "changed");
        }
    }
    // The time moves cross the six-hour windows and the limit reset; the Codex parent works until its children end.
    assert_eq!(states[0], json!(["waiting", "working", true, true, "working", "unknown"]));
    assert_eq!(states[10], json!(["working", "working", false, true, "working", "idle"]));
    assert_eq!(states[30], json!(["working", "unknown", false, true, "working", "idle"]));
    assert_eq!(states[54], json!(["unknown", "unknown", false, false, "unknown", "unknown"]));
    assert_eq!(states[55], json!(["unknown", "unknown", false, true, "unknown", "unknown"]));
}

/// The programs are looked up once for each engine, so a kept row does not depend on them: here they show which rows were built again.
#[test]
fn a_row_is_built_again_only_after_a_change() {
    let machine = no_machine();
    let thread = json!({
        "id": "ses_open", "externalId": "ses_open", "provider": "opencode", "source": "opencode-db", "title": "Open me",
        "cwd": "/work/app", "updatedAtMs": NOW - 1_000, "lifecycleRunning": true, "agentActivityAtMs": NOW - HOUR,
    });
    let is_kept = |second: Value, options: BuildOptions| {
        let mut state = RowState::default();
        let first = BuildOptions { has_open_code_programs: true, ..super::options(&machine, NOW) };
        build_switchboard_dashboard(&threads_of(&json!([thread])), vec![], &first, &mut state);
        let board = build_switchboard_dashboard(&threads_of(&json!([second])), vec![], &options, &mut state);
        board.threads[0].flag(key::OPENS_IN_KITTY)
    };
    assert!(is_kept(thread.clone(), options(&machine, NOW)));
    assert!(is_kept(thread.clone(), options(&machine, NOW + 5 * HOUR - 1)));
    assert!(!is_kept(with(&thread, json!({ "title": "New" })), options(&machine, NOW)));
    // The clock goes back, a status time passes, and the machine or the link type changes.
    assert!(!is_kept(thread.clone(), options(&machine, NOW - 1)));
    assert!(!is_kept(thread.clone(), options(&machine, NOW + 5 * HOUR)));
    let other = Machine { machine_id: MACHINE.to_owned(), ..no_machine() };
    assert!(!is_kept(thread.clone(), options(&other, NOW)));
    assert!(!is_kept(thread.clone(), BuildOptions { rune_scheme: Some("opencode"), ..options(&machine, NOW) }));
}
