//! Scans that trust the watchers (`dashboard-trusted-scans.test.mjs`), and what one engine keeps between its scans (`asb-data-performance.test.mjs`,
//! `reader-positions.test.mjs`). The baseline counts the file reads; here an edit that no watcher reported proves that a scan did not read its file.

use std::process::{Command, Stdio};

use asb_core::positions::{PositionOptions, ReaderPositions, reader_sections};
use asb_core::process::process_start;
use asb_engine::load::{SourceCheck, SourceHint};

use super::stores::{CODEX_TABLE, Stores, codex_event, codex_row, remote_session, uuid};
use super::*;

/// A Codex store and a Claude profile with sessions that have ended.
struct Watched {
    home: Stores,
    now_ms: i64,
}

fn local(number: usize) -> String {
    format!("local_{}", uuid(number))
}

fn prompt(at_ms: i64) -> Value {
    json!({ "type": "user", "timestamp": iso(at_ms), "message": { "role": "user", "content": "Made-up task" } })
}

fn success(at_ms: i64) -> Value {
    json!({ "type": "result", "timestamp": iso(at_ms), "subtype": "success" })
}

fn hint(source: &'static str, file_path: &str, index: bool) -> SourceHint {
    SourceHint { source, change: FileChange { file_path: file_path.to_owned(), index } }
}

impl Watched {
    fn new(codex_count: usize, claude_count: usize) -> Self {
        let watched = Self { home: Stores::new(&[("codex", "codex"), ("claude-desktop-code", "app")]), now_ms: NOW };
        let rows = (0..codex_count).map(|number| {
            append(&watched.rollout(number), jsonl(&[codex_event(NOW, json!({ "type": "task_complete" }))]));
            codex_row(&format!("codex-{number}"), &watched.rollout(number), &format!("Task {number}"), "vscode", NOW)
        });
        watched.home.sql("codex/state_5.sqlite", &format!("{CODEX_TABLE}{}", rows.collect::<String>()));
        for number in 0..claude_count {
            append(&watched.transcript(number), jsonl(&[prompt(NOW), success(NOW)]));
            let session = json!({ "sessionId": local(number), "cliSessionId": uuid(number), "title": format!("Task {number}"),
                "cwd": "/made-up/project", "createdAt": NOW, "lastActivityAt": NOW });
            write(&watched.metadata(number), session.to_string());
        }
        watched
    }

    fn rollout(&self, number: usize) -> String {
        self.home.at(&format!("codex/sessions/rollout-{number}.jsonl"))
    }

    fn transcript(&self, number: usize) -> String {
        self.home.at(&format!("projects/project/{}.jsonl", uuid(number)))
    }

    fn metadata(&self, number: usize) -> String {
        self.home.at(&format!("app/claude-code-sessions/{}.json", local(number)))
    }

    fn codex_edit(&self, number: usize, kind: &str) -> SourceHint {
        append(&self.rollout(number), jsonl(&[codex_event(self.now_ms, json!({ "type": kind }))]));
        hint("codex", &self.rollout(number), false)
    }

    fn claude_edit(&self, number: usize) -> SourceHint {
        append(&self.transcript(number), jsonl(&[prompt(self.now_ms)]));
        hint("claude", &self.transcript(number), false)
    }

    fn full(&self) -> Board {
        self.home.scan(self.now_ms)
    }

    /// The same scan by an engine that keeps nothing.
    fn fresh(&self) -> Board {
        let home = self.home.home();
        let readers = Readers::system(Arc::new(CodexReader::default()), &ClaudeSources::default(), home, &Env::new());
        run(load(&Loader::new(readers, no_tools(home)), &self.home.sources, self.now_ms))
    }

    /// A scan `after_ms` later whose watchers reported only these changes, as the engine starts it.
    fn trusted(&mut self, after_ms: i64, hints: &[SourceHint]) -> Board {
        self.now_ms += after_ms;
        for hint in hints {
            self.home.loader.readers.invalidate(hint.source, &hint.change);
        }
        let folders = ["codex", "app", "projects", "sessions"].map(|folder| self.home.at(folder)).to_vec();
        let changes = hints.iter().map(|hint| hint.change.clone()).collect();
        // The engine makes a full scan after a change with no name.
        let is_known = hints.iter().all(|hint| !hint.change.file_path.is_empty());
        let watch = WatchState { changes, directories: folders.clone(), recursive: folders, ..WatchState::default() };
        run(load_with(&self.home.loader, &self.home.sources, self.now_ms, is_known.then_some(&watch)))
    }
}

fn state<'a>(board: &'a Board, id: &str) -> &'a str {
    board.threads.iter().find(|row| row.text(key::EXTERNAL_ID) == id).unwrap().text(key::STATE)
}

fn check(board: &Board) -> &SourceCheck {
    board.hidden.source_check.as_ref().unwrap()
}

fn same_board(got: &Board, wanted: &Board, place: &str) {
    assert_eq!(got.to_json(), wanted.to_json(), "{place}");
    let hidden = |board: &Board| {
        let rows: Vec<_> = board.threads.iter().map(|row| format!("{:?}", row.hidden)).collect();
        (board.hidden.next_status_check_at_ms, rows)
    };
    assert_eq!(hidden(got), hidden(wanted), "the hidden fields of {place}");
}

#[test]
fn trusted_scans_read_only_the_hinted_sessions_and_give_the_rows_of_a_full_scan() {
    let mut watched = Watched::new(30, 5);
    let first = watched.full();
    assert_eq!(first.threads.len(), 35);
    watched.now_ms += 3_000;
    // No watcher reports these three edits.
    let missed = [watched.codex_edit(1, "task_started"), watched.claude_edit(1)];
    let title = fs::read_to_string(watched.metadata(2)).unwrap().replace("Task 2", "Renamed");
    write(&watched.metadata(2), title);
    let reported = watched.codex_edit(0, "task_started");
    let board = watched.trusted(0, &[reported]);
    assert_eq!(
        [state(&board, "codex-0"), state(&board, "codex-1"), state(&board, &local(1))],
        ["working", "idle", "idle"]
    );
    for row in board.threads.iter().filter(|row| row.text(key::ID) != "codex-0") {
        assert_eq!(row, find(&first, row.text(key::ID)));
    }
    // The next full scan finds them.
    let board = watched.full();
    assert_eq!([state(&board, "codex-1"), state(&board, &local(1))], ["working", "working"]);
    assert_eq!(board.threads.iter().filter(|row| row.text(key::TITLE) == "Renamed").count(), 1);
    same_board(&watched.trusted(3_000, &missed), &watched.full(), "a trusted scan");
    for round in 0..3 {
        watched.now_ms += 3_000;
        let kind = if round % 2 == 1 { "task_started" } else { "task_complete" };
        let hints = [watched.codex_edit(round, kind), watched.claude_edit(round)];
        same_board(&watched.trusted(0, &hints), &watched.full(), &format!("round {round}"));
    }
}

#[test]
fn the_live_session_records_are_read_again_only_after_a_change_of_their_folder() {
    let mut watched = Watched::new(0, 2);
    fs::create_dir(watched.home.at("sessions")).unwrap();
    let session = |number: usize| json!({ "sessionId": uuid(number), "hostSessionId": local(number), "status": "waiting", "waitingFor": "input needed" });
    assert_eq!(state(&watched.full(), &local(0)), "idle");
    watched.home.live_record("sessions", session(0));
    assert_eq!(state(&watched.trusted(3_000, &[]), &local(0)), "idle");
    let record = watched.home.at(&format!("sessions/{}.json", std::process::id()));
    let board = watched.trusted(3_000, &[hint("claude", &record, true)]);
    assert_eq!([0, 1].map(|number| state(&board, &local(number))), ["waiting", "idle"]);
}

#[test]
fn a_new_rollout_and_one_outside_the_watched_folders_are_read_by_trusted_scans() {
    let mut watched = Watched::new(2, 0);
    watched.full();
    let file = watched.home.at("codex/sessions/rollout-new.jsonl");
    append(&file, jsonl(&[codex_event(NOW, json!({ "type": "task_started" }))]));
    watched.home.sql("codex/state_5.sqlite", &codex_row("new", &file, "New task", "vscode", NOW));
    let database = hint("codex", &watched.home.at("codex/state_5.sqlite"), false);
    assert_eq!(state(&watched.trusted(3_000, &[hint("codex", &file, true), database.clone()]), "new"), "working");
    let outside = watched.home.at("unwatched.jsonl");
    fs::rename(&file, &outside).unwrap();
    watched
        .home
        .sql("codex/state_5.sqlite", &format!("update threads set rollout_path = '{outside}' where id = 'new'"));
    assert_eq!(state(&watched.trusted(3_000, std::slice::from_ref(&database)), "new"), "working");
    append(&outside, jsonl(&[codex_event(watched.now_ms, json!({ "type": "task_complete" }))]));
    assert_eq!(state(&watched.trusted(3_000, &[]), "new"), "idle");
    // A hint of a rollout with no row stays until a scan reads the rollout.
    let archive = |value: u8| {
        watched.home.sql(
            "codex/state_5.sqlite",
            &format!(
                "update threads set rollout_path = iif({value}, '', '{}') where id = 'codex-1'",
                watched.rollout(1)
            ),
        )
    };
    archive(1);
    let edited = watched.codex_edit(1, "task_started");
    archive(1);
    watched.trusted(3_000, &[edited, database.clone()]);
    watched.home.sql(
        "codex/state_5.sqlite",
        &format!("update threads set rollout_path = '{}' where id = 'codex-1'", watched.rollout(1)),
    );
    assert_eq!(state(&watched.trusted(3_000, &[database]), "codex-1"), "working");
}

#[test]
fn trusted_claude_scans_keep_the_decisions_by_the_file_time_of_copies_workflows_child_logs_and_metadata() {
    let mut watched = Watched::new(1, 4);
    let project = |part: &str| watched.home.at(&format!("projects/{part}"));
    let end = |at_ms: i64| json!({ "type": "assistant", "timestamp": iso(at_ms), "message": { "stop_reason": "end_turn", "content": "Done." } });
    let launch = |name: &str, result: Value| {
        let call = json!({ "type": "tool_use", "id": "launch", "name": name, "input": { "run_in_background": true } });
        jsonl(&[
            prompt(NOW - 50_000),
            json!({ "type": "assistant", "timestamp": iso(NOW - 49_000), "message": { "content": [call] } }),
            json!({ "type": "user", "timestamp": iso(NOW - 48_900), "message": { "content": [{ "type": "tool_result", "tool_use_id": "launch" }] }, "toolUseResult": result }),
            end(NOW - 48_000),
        ])
    };
    let copy = project(&format!("copy/{}.jsonl", uuid(0)));
    write(&copy, jsonl(&[prompt(NOW - 40_000)]));
    set_file_time(&watched.transcript(0), NOW - 60_000);
    set_file_time(&copy, NOW - 40_000);
    write(
        &watched.transcript(1),
        launch("Workflow", json!({ "status": "async_launched", "taskId": "task1", "runId": "wf_run1" })),
    );
    let workflow = project(&format!("project/{}/subagents/workflows/wf_run1/journal.jsonl", uuid(1)));
    write(&workflow, "{}\n");
    set_file_time(&workflow, NOW - 20_000);
    write(&watched.transcript(2), "{}\n");
    write(
        &watched.metadata(2),
        json!({ "sessionId": local(2), "cliSessionId": uuid(2), "title": "No turn yet" }).to_string(),
    );
    set_file_time(&watched.metadata(2), NOW - 10_000);
    write(
        &watched.transcript(3),
        launch("Agent", json!({ "status": "async_launched", "isAsync": true, "agentId": "kid" })),
    );
    let child = |folder: &str| project(&format!("project/{folder}/subagents/agent-kid.jsonl"));
    write(&child("old-a"), jsonl(&[prompt(NOW - 48_800), end(NOW - 45_000)]));
    set_file_time(&child("old-a"), NOW - 30_000);
    write(&child("old-b"), jsonl(&[prompt(NOW - 48_800)]));
    set_file_time(&child("old-b"), NOW - 20_000);
    let ended_child = child("old-a");

    let states = |board: &Board| [0, 1, 3].map(|number| state(board, &local(number)).to_owned());
    assert_eq!(states(&watched.full()), ["working", "working", "working"]);
    same_board(&watched.trusted(3_000, &[]), &watched.full(), "a scan with no change");
    let files = [watched.transcript(0), ended_child, watched.metadata(2)];
    for file in &files {
        set_file_time(file, NOW + 3_000);
    }
    set_file_time(&workflow, NOW - 60_000);
    let mut hints: Vec<_> = files.iter().map(|file| hint("claude", file, false)).collect();
    // Not one of the changes is seen before its event.
    assert_eq!(states(&watched.trusted(3_000, &[])), ["working", "working", "working"]);
    hints.push(hint("claude", &workflow, false));
    let board = watched.trusted(0, &hints);
    assert_eq!(states(&board), ["idle", "unknown", "idle"]);
    let updated =
        board.threads.iter().find(|row| row.text(key::EXTERNAL_ID) == local(2)).unwrap().ms(key::UPDATED_AT_MS);
    assert_eq!(updated, (NOW + 3_000) as f64);
    same_board(&board, &watched.full(), "the changed files");
}

#[test]
fn the_source_check_finds_a_lost_append_of_a_working_or_waiting_session_only() {
    let mut watched = Watched::new(3, 3);
    watched.now_ms += 3_000;
    let question = json!({ "type": "function_call", "name": "request_user_input", "call_id": "question", "arguments": r#"{"questions":[{"id":"one"}]}"# });
    let mut hints =
        vec![watched.codex_edit(0, "task_started"), watched.codex_edit(1, "task_started"), watched.claude_edit(0)];
    append(
        &watched.rollout(1),
        jsonl(&[json!({ "type": "response_item", "timestamp": iso(watched.now_ms), "payload": question })]),
    );
    let board = watched.trusted(0, &hints);
    let states = |board: &Board| ["codex-0", "codex-1", &local(0)].map(|id| state(board, id).to_owned());
    assert_eq!(states(&board), ["working", "waiting", "working"]);
    assert_eq!(check(&board).run(), []);
    // No watcher reports these edits. The check does not look at a session that has ended.
    watched.now_ms += 1_000;
    hints = vec![watched.codex_edit(0, "task_complete"), watched.codex_edit(1, "task_complete")];
    append(&watched.transcript(0), jsonl(&[success(watched.now_ms)]));
    hints.push(hint("claude", &watched.transcript(0), false));
    watched.codex_edit(2, "task_started");
    watched.claude_edit(1);
    // The two rollouts are read at the same time, so their order is free.
    let sorted = |mut hints: Vec<SourceHint>| {
        hints.sort_by(|a, b| a.change.file_path.cmp(&b.change.file_path));
        hints
    };
    let found = sorted(check(&board).run());
    assert_eq!(found, sorted(hints));
    let board = watched.trusted(29_000, &found);
    assert_eq!(states(&board), ["idle", "idle", "idle"]);
    assert_eq!(state(&board, "codex-2"), "idle");
    assert_eq!(check(&board).run(), []);
    // A file that is gone also makes the folder indices old.
    let started = watched.codex_edit(0, "task_started");
    let board = watched.trusted(0, &[started]);
    fs::remove_file(watched.rollout(0)).unwrap();
    assert_eq!(check(&board).run(), [hint("codex", &watched.rollout(0), true)]);
}

#[test]
fn an_ended_registry_process_with_no_file_event_makes_its_cli_card_leave_working() {
    let mut watched = Watched::new(0, 0);
    let mut command = Command::new("sleep");
    let mut child = asb_core::process::start(command.arg("30").stdout(Stdio::null())).unwrap();
    let start = process_start(child.id()).unwrap();
    append(&watched.transcript(0), jsonl(&[with(&prompt(NOW - 60_000), json!({ "entrypoint": "cli" }))]));
    let record = json!({ "pid": child.id(), "procStart": start, "name": "Made-up CLI", "sessionId": uuid(0), "entrypoint": "cli" });
    write(&watched.home.at(&format!("sessions/{}.json", child.id())), record.to_string());
    let board = watched.full();
    assert_eq!(state(&board, &uuid(0)), "working");
    assert_eq!(check(&board).run(), []);
    child.kill().unwrap();
    child.wait().unwrap();
    let hints = check(&board).run();
    assert_eq!(hints, [hint("claude", "", true)]);
    let board = watched.trusted(30_000, &hints);
    assert_eq!(
        fields(&board.threads[0], &["state", "reason"]),
        json!(["unknown", "The Claude Code process ended during a task."])
    );
}

/// "60 trusted scans with skipped loaders equal full builds across remote clock, session, and child changes"
#[test]
fn kept_loads_give_the_rows_of_a_new_engine_across_session_child_and_clock_changes() {
    let mut watched = Watched::new(2, 2);
    watched
        .home
        .remote_sessions(&[remote_session("cse_01Remote", json!({ "environment_kind": "anthropic_cloud" }))], NOW);
    let call = json!([{ "type": "tool_use", "id": "kid", "name": "Agent", "input": {} }]);
    let reply = json!({ "type": "user", "timestamp": iso(NOW + 2), "message": { "content": [{ "type": "tool_result", "tool_use_id": "kid" }] },
        "toolUseResult": { "status": "async_launched", "isAsync": true, "agentId": "kid" } });
    let launch = json!({ "type": "assistant", "timestamp": iso(NOW + 1), "message": { "content": call } });
    write(&watched.transcript(0), jsonl(&[prompt(NOW), launch, reply]));
    let child = watched.home.at(&format!("projects/project/{}/subagents/agent-kid.jsonl", uuid(0)));
    write(&child, jsonl(&[prompt(NOW)]));
    watched.full();
    for step in 0..40 {
        watched.now_ms += match step {
            12 => 301_000,
            // The status of the cached remote session is too old from here on.
            30 => 7 * HOUR,
            _ => 3_000,
        };
        let hints = match step {
            6 => {
                append(
                    &watched.transcript(10),
                    jsonl(&[with(&prompt(watched.now_ms), json!({ "entrypoint": "cli" }))]),
                );
                vec![hint("claude", &watched.transcript(10), true)]
            }
            18 => {
                append(&watched.transcript(1), jsonl(&[prompt(watched.now_ms), success(watched.now_ms)]));
                vec![hint("claude", &watched.transcript(1), false)]
            }
            24 => {
                append(&child, jsonl(&[success(watched.now_ms)]));
                vec![hint("claude", &child, false)]
            }
            _ if step % 7 == 0 => {
                let kind = if step % 14 == 0 { "task_complete" } else { "task_started" };
                vec![watched.codex_edit(step % 2, kind)]
            }
            _ => vec![],
        };
        same_board(&watched.trusted(0, &hints), &watched.fresh(), &format!("step {step}"));
    }
}

#[test]
fn a_kept_load_gets_the_new_label_color_and_number_of_its_source_and_goes_with_it() {
    let mut watched = Watched::new(1, 1);
    let is_shown = |board: &Board| -> Vec<Value> {
        let names = ["provider", "sourceLabel", "sourceColor", "sourceNumber", "sourceCount"];
        board.threads.iter().filter(|row| row.text(key::PROVIDER) == "codex").map(|row| fields(row, &names)).collect()
    };
    watched.full();
    let change = |source: &AppSource, extra: Value| AppSource::from_fields(&with(&source.to_json().to_value(), extra));
    let [codex, claude] = &*watched.home.sources else { unreachable!() };
    let other = change(
        codex,
        json!({ "id": "other", "label": "Other", "color": "#abcdef", "dataDir": watched.home.at("none") }),
    );
    let renamed = change(codex, json!({ "label": "Renamed", "color": "#123456" }));
    let off = change(codex, json!({ "enabled": false }));
    let (codex, claude) = (codex.clone(), claude.clone());
    watched.home.sources = vec![other, renamed, claude.clone()];
    let board = watched.trusted(3_000, &[]);
    assert_eq!(is_shown(&board), [json!(["codex", "Renamed", "#123456", 2, 2])]);
    same_board(&board, &watched.fresh(), "a new label");
    // A source that was off is read in full again: a trusted scan has no kept read of its files.
    watched.home.sources = vec![off, claude.clone()];
    assert_eq!(watched.trusted(3_000, &[]).threads.len(), 1);
    watched.codex_edit(0, "task_started");
    watched.home.sources = vec![codex, claude];
    let board = watched.trusted(3_000, &[]);
    assert_eq!(state(&board, "codex-0"), "working");
    same_board(&board, &watched.fresh(), "a source that is on again");
}

/// 1.26.0 has one place for the kept loads of a source ID, also when the source gets another app and its old one back.
#[test]
fn a_source_that_had_another_app_for_a_while_is_read_again() {
    let mut watched = Watched::new(1, 1);
    let claude = watched.home.sources[1].clone();
    let change = |extra: Value| AppSource::from_fields(&with(&claude.to_json().to_value(), extra));
    for (other, wanted) in [(json!({ "provider": "codex" }), "working"), (json!({ "enabled": false }), "idle")] {
        fs::remove_file(watched.transcript(0)).unwrap();
        append(&watched.transcript(0), jsonl(&[prompt(NOW), success(NOW)]));
        assert_eq!(state(&watched.full(), &local(0)), "idle");
        watched.home.sources[1] = change(other);
        let edit = watched.claude_edit(0);
        watched.trusted(3_000, &[edit]);
        watched.home.sources[1] = claude.clone();
        // A source that is off keeps its place, so the edit that came then shows only after a full scan.
        assert_eq!(state(&watched.trusted(3_000, &[]), &local(0)), wanted);
        assert_eq!(state(&watched.full(), &local(0)), "working");
    }
}

/// The good answer for the folder of a source goes in the same way.
#[test]
fn the_folder_of_a_source_that_had_another_app_for_a_while_is_checked_again() {
    for (other, wanted) in [(json!({ "provider": "codex" }), "missing"), (json!({ "enabled": false }), "ready")] {
        let home = TempDir::new().unwrap();
        let folder = at(&home, "store");
        fs::create_dir(&folder).unwrap();
        let loader = Loader::new(no_readers(), no_tools(home.path().to_str().unwrap()));
        let watch =
            WatchState { directories: vec![folder.clone()], recursive: vec![folder.clone()], ..WatchState::default() };
        let store = source("opencode", &folder);
        let changed = AppSource::from_fields(&with(&store.to_json().to_value(), other));
        let status = |source: &AppSource| {
            let board = run(load_with(&loader, std::slice::from_ref(source), NOW, Some(&watch)));
            board.providers[0].status
        };
        assert_eq!(status(&store), "ready");
        status(&changed);
        fs::remove_dir(&folder).unwrap();
        assert_eq!(status(&store), wanted);
    }
}

/// `lifecycleRunning` is `undefined` with no transcript and `null` with one that has no turn yet, and `sameRowThread` counts the difference. So the row
/// is a new one, with the approval that opened in the same scan: `sameRowThread` does not see that change.
#[test]
fn a_transcript_with_no_turn_makes_a_new_row_with_the_open_approval() {
    for (has_transcript, wanted) in [(true, vec![uuid(0)]), (false, vec![])] {
        let mut watched = Watched::new(0, 1);
        fs::remove_file(watched.transcript(0)).unwrap();
        fs::create_dir(watched.home.at("sessions")).unwrap();
        let record = |waiting_for: &str| {
            let times = json!({ "sessionId": uuid(0), "hostSessionId": local(0), "status": "waiting", "statusUpdatedAt": NOW - 700 });
            watched.home.live_record("sessions", with(&times, json!({ "waitingFor": waiting_for })));
        };
        record("another wait");
        assert!(watched.full().threads[0].hidden.approval_sessions.is_empty());
        record("permission prompt");
        if has_transcript {
            // The folder of the transcript needs another file time than at the last scan.
            std::thread::sleep(std::time::Duration::from_millis(12));
            write(&watched.transcript(0), "");
        }
        watched.now_ms += 1_000;
        let board = watched.full();
        assert_eq!((state(&board, &local(0)), &board.threads[0].hidden.approval_sessions), ("unknown", &wanted));
    }
}

#[test]
fn two_stores_share_a_log_and_disabling_one_preserves_the_other() {
    for provider in ["codex", "claude-desktop-code"] {
        let mut home = Stores::new(&[(provider, "one/store"), (provider, "two/store")]);
        let log = home.at("logs/project/shared.jsonl");
        let (start, end) = if provider == "codex" {
            let event = |at_ms: i64, kind: &str| codex_event(at_ms, json!({ "type": kind }));
            (event(NOW - 1000, "task_started"), event(NOW + 100, "task_complete"))
        } else {
            (prompt(NOW - 1000), success(NOW + 100))
        };
        append(&log, jsonl(&[start]));
        for (number, store) in ["one", "two"].into_iter().enumerate() {
            if provider == "codex" {
                let row = codex_row(&uuid(number), &log, &format!("Task {store}"), "vscode", NOW);
                home.sql(&format!("{store}/store/state_5.sqlite"), &format!("{CODEX_TABLE}{row}"));
            } else {
                let session = json!({ "sessionId": local(number), "cliSessionId": "shared", "title": format!("Task {store}"), "createdAt": NOW - 1000, "lastActivityAt": NOW });
                write(
                    &home.at(&format!("{store}/store/claude-code-sessions/{}.json", local(number))),
                    session.to_string(),
                );
            }
        }
        let logs = home.at("logs");
        let sources = |is_on: bool| -> Vec<AppSource> {
            let extra = |id: &str, enabled: bool| json!({ "id": id, "projectsDir": logs, "enabled": enabled });
            home.sources
                .iter()
                .zip([("one", is_on), ("two", true)])
                .map(|(source, (id, enabled))| {
                    AppSource::from_fields(&with(&source.to_json().to_value(), extra(id, enabled)))
                })
                .collect()
        };
        let (both, one) = (sources(true), sources(false));
        home.sources = both;
        assert_eq!(home.scan(NOW).threads.len(), 2, "{provider}");
        home.sources = one;
        assert_eq!(home.scan(NOW).threads.len(), 1, "{provider}");
        append(&log, jsonl(&[end]));
        let board = home.scan(NOW);
        assert_eq!(
            fields(&board.threads[0], &["title", "state", "completionAtMs"]),
            json!(["Task two", "idle", NOW + 100]),
            "{provider}"
        );
    }
}

/// The board of a new engine and the logs that it decompressed. With a file, the engine keeps its reader positions there.
fn engine(home: &Stores, file: Option<&str>) -> (Board, u64) {
    let (codex, claude) = (Arc::new(CodexReader::default()), ClaudeSources::default());
    let positions = file.map(|file| {
        let mut options = PositionOptions::new(file, || Some(vec![7; 32]));
        options.now_ms = Box::new(|| NOW);
        let positions = ReaderPositions::new(options, reader_sections(&codex, &claude));
        positions.ready();
        positions
    });
    let readers = Readers::system(codex.clone(), &claude, home.home(), &Env::new());
    let board = run(load(&Loader::new(readers, no_tools(home.home())), &home.sources, NOW));
    if let Some(positions) = positions {
        positions.flush();
    }
    (board, codex.stats().decompressions)
}

/// "a new engine with saved reader positions shows the same rows as a full read", with the rest of its cases in `asb-core`.
#[test]
fn a_new_engine_with_saved_reader_positions_shows_the_rows_of_a_full_read() {
    let watched = Watched::new(3, 3);
    // Logs that are longer than the part that a reader takes first.
    let filler = |at_ms: i64| {
        let events = (0..400).map(|_| codex_event(at_ms, json!({ "type": "tool_output", "text": "x".repeat(2000) })));
        jsonl(&events.collect::<Vec<_>>())
    };
    for number in 0..2 {
        watched.codex_edit(number, "task_started");
        append(&watched.rollout(number), filler(NOW));
        watched.claude_edit(number);
        let progress = json!({ "type": "progress", "timestamp": iso(NOW), "data": "x".repeat(2000) });
        append(&watched.transcript(number), jsonl(&vec![progress; 100]));
    }
    let file = watched.home.at("cache/asb/readers/positions.json");
    let engine = || engine(&watched.home, Some(&file)).0;
    let states = |board: &Board| ["codex-0", "codex-1", &local(0), &local(1)].map(|id| state(board, id).to_owned());
    assert_eq!(states(&engine()), ["working"; 4]);
    assert!(fs::metadata(&file).unwrap().len() > 1000);
    watched.codex_edit(0, "task_complete");
    append(&watched.transcript(0), jsonl(&[success(NOW)]));
    let board = engine();
    assert_eq!(states(&board), ["idle", "working", "idle", "working"]);
    same_board(&board, &watched.fresh(), "an engine with saved positions");
    // A saved position does not hide a log that is gone.
    for number in 0..3 {
        fs::remove_file(watched.rollout(number)).unwrap();
    }
    assert_eq!(engine().providers[0].status, "warning");
}

fn ago(minutes: i64) -> i64 {
    NOW - minutes * 60_000
}

fn event(minutes: i64, payload: Value) -> Value {
    codex_event(ago(minutes), payload)
}

/// `count` events of about 2 KB that have no meaning for the row.
fn long_events(count: usize, minutes: i64, kind: &str) -> Vec<Value> {
    vec![event(minutes, json!({ "type": kind, "text": "x".repeat(2000) })); count]
}

/// The database of these logs. The title of a row is the name of its log.
fn codex_store(home: &Stores, logs: &[(&str, i64)]) {
    let rows = logs.iter().map(|(name, updated)| codex_row(name, &rollout(home, name), name, "vscode", ago(*updated)));
    home.sql("codex/state_5.sqlite", &format!("{CODEX_TABLE}{}", rows.collect::<String>()));
}

fn rollout(home: &Stores, name: &str) -> String {
    home.at(&format!("codex/sessions/rollout-{name}.jsonl"))
}

#[test]
fn a_new_engine_with_saved_reader_positions_keeps_the_row_time_of_the_last_turn_after_an_open_writes_settings_entries()
{
    let home = Stores::new(&[("codex", "codex")]);
    let turn = |start, end| {
        let answer = json!({ "type": "agent_message", "message": "Made-up", "phase": "final_answer" });
        let started = event(start, json!({ "type": "task_started" }));
        vec![started, event(end, answer), event(end, json!({ "type": "task_complete" }))]
    };
    let settings = |count, minutes| long_events(count, minutes, "thread_settings_applied");
    // 160 settings entries are larger than the 256 KiB tail that a reader takes first, so that tail has no entry of the turn.
    let logs = [
        ("many", [turn(95, 80), settings(160, 30)].concat(), settings(5, 2)),
        ("few", [turn(100, 85), settings(10, 30)].concat(), settings(3, 2)),
        ("later", [turn(90, 75), settings(160, 30)].concat(), turn(2, 1)),
    ];
    for (name, lines, _) in &logs {
        append(&rollout(&home, name), jsonl(lines));
    }
    // The open moved the time of the database to this moment.
    codex_store(&home, &logs.each_ref().map(|(name, ..)| (*name, 0)));
    let file = home.at("cache/asb/readers/positions.json");
    let times = |board: &Board| ["many", "few", "later"].map(|name| find(board, name).ms(key::UPDATED_AT_MS) as i64);
    assert_eq!(times(&engine(&home, Some(&file)).0), [80, 85, 75].map(ago));
    for (name, _, more) in &logs {
        append(&rollout(&home, name), jsonl(more));
    }
    let restarted = engine(&home, Some(&file)).0;
    assert_eq!(times(&restarted), [80, 85, 1].map(ago));
    same_board(&restarted, &engine(&home, None).0, "a new engine with saved positions");
}

#[test]
fn compressed_codex_logs_give_the_same_dashboard_rows_after_an_engine_restart_as_an_uncached_full_read() {
    let home = Stores::new(&[("codex", "codex")]);
    let started = |minutes| event(minutes, json!({ "type": "task_started" }));
    let failed = |minutes, error: Value| event(minutes, json!({ "type": "task_complete", "error": error }));
    let questions = json!({ "questions": [{ "id": "one", "question": "Made-up?" }] }).to_string();
    let question =
        json!({ "type": "function_call", "name": "request_user_input", "call_id": "call_1", "arguments": questions });
    let window = json!({ "primary": { "used_percent": 98, "resets_at": (NOW + HOUR) / 1000 } });
    let limit = json!({ "codex_error_info": "usage_limit_exceeded", "message": "Made-up" });
    let logs = [
        ("working", vec![event(30, json!({ "type": "user_message", "message": "Made-up" })), started(29)], 1),
        ("done", vec![started(90), event(80, json!({ "type": "task_complete" }))], 70),
        ("failed", vec![started(90), failed(85, json!({ "message": "Made-up" }))], 80),
        ("aborted", vec![started(90), event(85, json!({ "type": "turn_aborted" }))], 80),
        ("question", vec![started(20), event(19, question)], 2),
        (
            "limited",
            vec![started(50), event(49, json!({ "type": "token_count", "rate_limits": window })), failed(48, limit)],
            47,
        ),
    ];
    for (name, lines, filler_at) in &logs {
        let text = jsonl(&[lines.clone(), long_events(5, *filler_at, "tool_output")].concat());
        write(&format!("{}.zst", rollout(&home, name)), zstd::bulk::compress(text.as_bytes(), 1).unwrap());
    }
    codex_store(&home, &logs.each_ref().map(|(name, ..)| (*name, 0)));
    let file = home.at("cache/asb/readers/positions.json");
    let (first, first_count) = engine(&home, Some(&file));
    let (restarted, restart_count) = engine(&home, Some(&file));
    let (full, full_count) = engine(&home, None);
    assert_eq!([first_count, restart_count, full_count], [6, 0, 6]);
    same_board(&first, &full, "a first engine");
    same_board(&restarted, &full, "a new engine with saved positions");
    let row = |name| fields(find(&restarted, name), &["state", "lastOutcome", "questionPending", "limitResetsAtMs"]);
    assert_eq!(
        logs.each_ref().map(|(name, ..)| row(*name)),
        [
            json!(["working", "", false, 0]),
            json!(["idle", "", false, 0]),
            json!(["idle", "failed", false, 0]),
            json!(["idle", "stopped", false, 0]),
            json!(["waiting", "", true, 0]),
            json!(["idle", "limit", false, NOW + HOUR]),
        ]
    );
}
