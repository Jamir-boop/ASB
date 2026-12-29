//! The Codex reader and `insights` against `fixtures/codex.json`, which `fixtures/make-codex.mjs` made with the baseline modules.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::sync::{Arc, LazyLock};

use asb_core::codex::database::{discover_codex_state_database, parse_session_index};
use asb_core::codex::native_read::{codex_native_read_status, parse_codex_global_state};
use asb_core::codex::rollout::{RolloutOptions, RolloutReader};
use asb_core::codex::rows::{CodexReader, DashboardOptions};
use asb_core::codex::signals::{RolloutSignals, parse_rollout_signals};
use asb_core::insights::{
    SessionTitles, ThreadTree, column_json, normalize_dashboard_threads, normalize_thread, title_column,
};
use asb_core::js;
use asb_core::platform::Platform;
use asb_core::reader::{FileChange, FileScan, SourceReader, WatchState};
use asb_core::sqlite::Row;
use asb_core::thread::Thread;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use tempfile::TempDir;

use super::support::{append, save, sections, set_file_time, signals_value, trusted, use_positions, uuid};
use crate::support::at;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex.json");
    let file = std::env::var("ASB_CODEX_VALUES").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

fn shown(value: &Value) -> String {
    let text = js::stringify(value);
    if text.len() <= 3000 { text } else { format!("{}...", js::utf16_slice(&text, 0, Some(3000))) }
}

/// Runs `check` for each row of a table, which gives pairs of a result and the wanted value, and fails with the first rows that differ.
fn each(table: &str, check: impl Fn(&[Value]) -> Vec<(Value, Value)>) {
    let rows = VALUES[table].as_array().unwrap();
    assert!(rows.len() > 5, "{table}");
    let mut failures = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let results = check(row.as_array().unwrap());
        if let Some((got, wanted)) = results.into_iter().find(|(got, wanted)| got != wanted) {
            failures.push(format!("{index}: {}\n  got    {}\n  wanted {}", shown(row), shown(&got), shown(&wanted)));
        }
    }
    let count = failures.len();
    failures.truncate(5);
    assert!(count == 0, "{table}: {count} of {} differ\n{}", rows.len(), failures.join("\n"));
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// The signals with the `null` that `JSON.stringify` writes for an infinite number.
fn signals_of(signals: &RolloutSignals) -> Value {
    let mut value = js::parse(&js::stringify(&signals_value(signals))).unwrap();
    value["unreadable"] = signals.unreadable.into();
    value
}

#[test]
fn the_signals_of_a_text_are_the_signals_of_the_baseline() {
    each("parse", |row| {
        let signals = parse_rollout_signals(str(&row[0])).map_or(Value::Null, |signals| signals_of(&signals));
        vec![(signals, row[1].clone())]
    });
}

#[test]
fn the_same_messages_end_an_open_question() {
    let call = json!({ "type": "function_call", "name": "request_user_input", "call_id": "q", "arguments": "{\"questions\":[{}]}" });
    each("human", |row| {
        let message = json!({ "payload": { "type": "user_message", "message": row[0] } });
        let signals = parse_rollout_signals(&format!("{call}\n{message}")).unwrap();
        vec![(Value::from(!signals.questions.awaiting_user_input), row[1].clone())]
    });
}

/// The parts of a file: a text with one character for each byte, and how often it comes.
fn bytes_of(parts: &Value) -> Vec<u8> {
    let part = |part: &Value| {
        let bytes: Vec<u8> = str(&part[0]).chars().map(|char| u8::try_from(char).unwrap()).collect();
        bytes.repeat(part[1].as_u64().unwrap() as usize)
    };
    parts.as_array().unwrap().iter().flat_map(part).collect()
}

fn stats_of(reader: &RolloutReader) -> [u64; 5] {
    let stats = reader.stats();
    [stats.hits, stats.misses, stats.bytes_read, stats.decompressions, stats.lifecycle_bytes_read]
}

/// The records of both sections, without the fields that the file system and the clock give.
fn records_of(reader: &Arc<RolloutReader>) -> Value {
    let records = sections(reader).map(|section| {
        let records = section.records().into_iter().map(|record| {
            let name = asb_core::path::basename(&record.file_path).to_owned();
            let mut entry = record.entry.clone();
            for key in ["atMs", "dev", "ino", "mtimeMs", "ctimeMs"] {
                entry.shift_remove(key).unwrap();
            }
            assert_eq!(entry.insert("guard".into(), super::support::digest(&record.guard).into()), Some(Value::Null));
            js::parse(&js::stringify(&json!([name, entry]))).unwrap()
        });
        records.collect::<Vec<_>>()
    });
    json!(records)
}

/// The steps of one case in a folder of its own, and the results that differ.
fn run(steps: &[Value]) -> Vec<(Value, Value)> {
    let folder = TempDir::new().unwrap();
    let mut reader = Arc::new(RolloutReader::default());
    let mut results = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let step = step.as_array().unwrap();
        let file = step.get(1).and_then(Value::as_str).map(|name| at(&folder, name));
        let file = file.as_deref();
        let number = |index: usize| step[index].as_u64().unwrap();
        match str(&step[0]) {
            "write" => fs::write(file.unwrap(), bytes_of(&step[2])).unwrap(),
            "append" => append(file.unwrap(), bytes_of(&step[2])),
            "truncate" => File::options().write(true).open(file.unwrap()).unwrap().set_len(number(2)).unwrap(),
            "touch" => set_file_time(file.unwrap(), step[2].as_i64().unwrap() * 1000),
            "remove" => fs::remove_file(file.unwrap()).unwrap(),
            "replace" => {
                fs::copy(file.unwrap(), at(&folder, "new")).unwrap();
                // Two copies in one clock tick can have the same number, size, and times.
                set_file_time(at(&folder, "new"), 1_766_100_000_000 + index as i64 * 1000);
                fs::rename(at(&folder, "new"), file.unwrap()).unwrap();
            }
            "invalidate" => reader.invalidate(file),
            "positions" if step[1] == true => use_positions(&reader, Default::default()),
            "positions" => {}
            "restart" => {
                let saved = save(&reader);
                reader = Arc::new(RolloutReader::default());
                if step[1] == true {
                    use_positions(&reader, saved);
                }
            }
            "records" => results.push((records_of(&reader), step[2].clone())),
            "read" => {
                let options = RolloutOptions {
                    initial_bytes: number(2),
                    max_bytes: number(3),
                    signal_cache_limit: if step.len() > 6 { number(5) as usize } else { 5000 },
                    cache_scope: "scope",
                };
                let scan =
                    if step[4] == true { trusted(folder.path().to_str().unwrap()) } else { FileScan::untrusted() };
                let before = stats_of(&reader);
                let signals = reader.read(file.unwrap(), &options, &scan);
                let after = stats_of(&reader);
                let stats: Vec<u64> = after.iter().zip(before).map(|(after, before)| after - before).collect();
                let files = scan.status_files();
                let files: Vec<&str> = files.keys().map(|file| asb_core::path::basename(file)).collect();
                results.push((json!([signals_of(&signals), stats, files]), step.last().unwrap().clone()));
            }
            other => panic!("{other}"),
        }
        if let Some((got, wanted)) = results.last().filter(|(got, wanted)| got != wanted) {
            return vec![(json!([index, got]), json!([index, wanted]))];
        }
    }
    results
}

/// On Windows, a copy or a rename in the same moment can give other times and file IDs than the baseline had on Linux.
#[cfg_attr(windows, ignore = "the cases have the results of Linux")]
#[test]
fn logs_that_change_have_the_signals_the_reads_and_the_records_of_the_baseline() {
    each("scans", run);
}

/// A copy of the record with one change: a path and a new value, or no value to delete the field.
fn changed(record: &Value, path: &[Value], value: Option<&Value>) -> Value {
    let Some((key, rest)) = path.split_first() else { return value.unwrap().clone() };
    let mut copy = record.as_object().unwrap().clone();
    if !rest.is_empty() {
        let inner = changed(&copy[str(key)], rest, value);
        copy.insert(str(key).to_owned(), inner);
    } else if let Some(value) = value {
        copy.insert(str(key).to_owned(), value.clone());
    } else {
        copy.shift_remove(str(key));
    }
    Value::Object(copy)
}

#[test]
fn the_same_saved_records_are_valid() {
    let reader = Arc::new(RolloutReader::default());
    for (table, section) in ["activityRecords", "tailRecords"].into_iter().zip(sections(&reader)) {
        let base = &VALUES[table][0][0];
        each(table, |row| {
            let record = match row[1].as_array().unwrap().as_slice() {
                [] => row[0].clone(),
                [path, value @ ..] => changed(base, path.as_array().unwrap(), value.first()),
            };
            vec![(section.valid(&record).into(), row[2].clone())]
        });
    }
    assert_eq!(sections(&reader).map(|section| section.name()), ["codex", "codexTail"]);
    assert_eq!(sections(&reader).map(|section| section.version()), ["codex-1", "codex-tail-1"]);
}

/// The fields of a thread that have no default value.
fn thread_value(thread: &Thread) -> Value {
    let mut fields = Map::new();
    let numbers = [
        ("createdAtMs", thread.created_at_ms),
        ("updatedAtMs", thread.updated_at_ms),
        ("tokensUsed", thread.tokens_used),
        ("agentStartedAtMs", thread.agent_started_at_ms),
        ("latestLifecycleAtMs", thread.latest_lifecycle_at_ms),
        ("latestTaskStartedAtMs", thread.latest_task_started_at_ms),
        ("latestTaskEndedAtMs", thread.latest_task_ended_at_ms),
        ("latestUserMessageAtMs", thread.latest_user_message_at_ms),
        ("latestAgentFinalAtMs", thread.latest_agent_final_at_ms),
        ("latestUserQuestionAtMs", thread.latest_user_question_at_ms),
        ("latestBlockingQuestionAtMs", thread.latest_blocking_question_at_ms),
        ("pendingToolAtMs", thread.pending_tool_at_ms),
        ("limitResetsAtMs", thread.limit_resets_at_ms),
        ("limitStoppedAtMs", thread.limit_stopped_at_ms),
        ("subagentCount", f64::from(thread.subagent_count)),
        ("groupUpdatedAtMs", thread.group_updated_at_ms),
        ("subagentDepth", thread.subagent_depth.unwrap_or(0.0)),
    ];
    let flags = [
        ("archived", thread.archived),
        ("canOpen", thread.can_open),
        ("isSubagent", thread.is_subagent),
        ("activeGoal", thread.active_goal),
        ("agentRunning", thread.agent_running),
        ("awaitingUserInput", thread.awaiting_user_input),
        ("userQuestionBlocking", thread.user_question_blocking),
        ("awaitingPermission", thread.awaiting_permission),
        ("limitStopped", thread.limit_stopped),
    ];
    let texts = [
        ("id", &thread.id),
        ("externalId", &thread.external_id),
        ("provider", &thread.provider),
        ("providerLabel", &thread.provider_label),
        ("title", &thread.title),
        ("cwd", &thread.cwd),
        ("projectName", &thread.project_name),
        ("source", &thread.source),
        ("model", &thread.model),
        ("reasoningEffort", &thread.reasoning_effort),
        ("threadSource", &thread.thread_source),
        ("originator", &thread.originator),
        ("creatorAccountId", &thread.creator_account_id),
        ("creatorUserId", &thread.creator_user_id),
        ("rolloutPath", &thread.rollout_path),
        ("gitBranch", &thread.git_branch),
        ("appDeepLink", &thread.app_deep_link),
        ("parentThreadId", &thread.parent_thread_id),
        ("agentNickname", &thread.agent_nickname),
        ("agentRole", &thread.agent_role),
        ("latestLifecycleKind", &thread.latest_lifecycle_kind),
        ("latestTaskEndKind", &thread.latest_task_end_kind),
        ("readStatus", &thread.read_status),
        ("parentThreadTitle", &thread.parent_thread_title),
        ("parentThreadProjectName", &thread.parent_thread_project_name),
        ("parentThreadProviderLabel", &thread.parent_thread_provider_label),
        ("hostThreadId", &thread.host_thread_id),
    ];
    let lists = [("childThreadIds", &thread.child_thread_ids), ("descendantThreadIds", &thread.descendant_thread_ids)];
    let mut add = |key: &str, is_set: bool, value: Value| {
        if is_set {
            fields.insert(key.to_owned(), value);
        }
    };
    numbers.into_iter().for_each(|(key, value)| add(key, value != 0.0, js::number(value)));
    flags.into_iter().for_each(|(key, value)| add(key, value, value.into()));
    texts.into_iter().for_each(|(key, value)| add(key, !value.is_empty(), value.as_str().into()));
    lists.into_iter().for_each(|(key, value)| add(key, !value.is_empty(), json!(value)));
    add(
        "agentActivityAtMs",
        thread.agent_activity_at_ms.is_some(),
        js::number(thread.agent_activity_at_ms.unwrap_or(0.0)),
    );
    add("lifecycleRunning", thread.lifecycle_running.is_some(), json!(thread.lifecycle_running));
    add("nativeUnread", thread.native_unread.is_some(), json!(thread.native_unread));
    assert!(thread.incoming_messages.is_empty());
    Value::Object(fields)
}

#[cfg_attr(windows, ignore = "the cases have the results of Linux")]
#[test]
fn the_same_rows_give_the_same_threads() {
    let titles: SessionTitles = [(uuid(1), "Index title"), (uuid(2), "Other"), ("abc".into(), "Short")]
        .map(|(id, title)| (id, title.into()))
        .into();
    each("rows", |row| {
        let columns = Row(row[0].as_object().unwrap().clone());
        let thread = |titles| match normalize_thread(&columns, titles) {
            Ok(thread) => thread_value(&thread),
            Err(error) => error.message.into(),
        };
        let title = |titles, wanted: &Value| {
            let title = column_json(&title_column(&columns, titles));
            (if wanted.is_null() { Value::Null } else { json!({ "title": title }) }, wanted.clone())
        };
        vec![
            (thread(Some(&titles)), row[1].clone()),
            (thread(None), row[2].clone()),
            title(Some(&titles), &row[3]),
            title(None, &row[4]),
        ]
    });
}

#[test]
fn the_same_threads_have_the_same_subagent_tree() {
    each("trees", |row| {
        let number = |value: &Value| value.as_u64().unwrap() as u32;
        let threads: Vec<Arc<Thread>> = row[0]
            .as_array()
            .unwrap()
            .iter()
            .map(|thread| {
                Arc::new(Thread {
                    id: str(&thread["id"]).into(),
                    title: str(&thread["title"]).into(),
                    project_name: str(&thread["projectName"]).into(),
                    provider_label: str(&thread["providerLabel"]).into(),
                    is_subagent: thread["isSubagent"] == true,
                    parent_thread_id: str(&thread["parentThreadId"]).into(),
                    updated_at_ms: thread["updatedAtMs"].as_f64().unwrap(),
                    embedded_subagent_count: number(&thread["embeddedSubagentCount"]),
                    embedded_subagent_updated_at_ms: thread["embeddedSubagentUpdatedAtMs"].as_f64().unwrap(),
                    ..Thread::default()
                })
            })
            .collect();
        let mut tree = ThreadTree::new(threads.iter().map(|thread| &**thread));
        let asked = row[1].as_array().unwrap().iter();
        let asked: Vec<Value> = asked.map(|asked| json!([asked[0], &*tree.descendants_of(str(&asked[0]))])).collect();
        let normalized: Vec<Value> = normalize_dashboard_threads(&threads).iter().map(thread_value).collect();
        vec![(asked.into(), row[1].clone()), (normalized.into(), row[2].clone())]
    });
}

#[test]
fn the_same_app_states_give_the_same_read_marks() {
    let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let upper_id = id.to_uppercase();
    let account = "account\"é";
    let readers = [
        (id, account, "user"),
        (&upper_id, account, "user"),
        (id, account, "other"),
        (id, "", "user"),
        (id, account, ""),
    ];
    each("statuses", |row| {
        let state = parse_codex_global_state(str(&row[0])).unwrap_or_default();
        let statuses = readers.map(|(id, account_id, user_id)| {
            match codex_native_read_status(id, &account_id.into(), &user_id.into(), &state) {
                Ok(read) => json!([read.native_unread, read.read_status]),
                Err(error) => error.to_string().into(),
            }
        });
        vec![(json!(statuses), row[1].clone())]
    });
}

#[test]
fn the_same_session_index_gives_the_same_titles() {
    each("indexes", |row| {
        let titles: BTreeMap<_, _> = parse_session_index(str(&row[0])).into_iter().collect();
        let wanted: BTreeMap<_, _> = row[1]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| (str(&pair[0]).to_owned(), str(&pair[1]).to_owned()))
            .collect();
        vec![(json!(titles), json!(wanted))]
    });
}

#[test]
fn the_newest_state_database_is_the_one_of_the_baseline() {
    each("discovered", |row| {
        let folder = TempDir::new().unwrap();
        for name in row[0].as_array().into_iter().flatten() {
            fs::write(at(&folder, str(name)), "").unwrap();
        }
        let home = at(&folder, if row[0].is_null() { "none" } else { "" });
        let database = discover_codex_state_database(&home);
        vec![(asb_core::path::basename(&database).into(), row[1].clone())]
    });
}

#[cfg_attr(windows, ignore = "the cases have the results of Linux")]
#[test]
fn whole_loads_give_the_threads_of_the_baseline() {
    let now_ms = js::date_parse("2026-12-22T12:00:00Z").unwrap();
    each("loads", |row| {
        let folder = TempDir::new().unwrap();
        let home = folder.path().to_str().unwrap();
        let case = &row[0];
        // The writer stays open, so that the rows of a WAL database are in its WAL file.
        let database = Connection::open(at(&folder, "state_5.sqlite")).unwrap();
        for statement in case["statements"].as_array().unwrap() {
            database.execute_batch(&str(statement).replace("{dir}", home)).unwrap();
        }
        for (name, content) in case["files"].as_object().unwrap() {
            fs::write(at(&folder, name), str(content)).unwrap();
        }
        let options = DashboardOptions {
            cache_scope: home.to_owned(),
            max_rollouts: case["maxRollouts"].as_u64().unwrap() as usize,
            initial_rollout_bytes: case["initial"].as_u64().unwrap(),
            max_rollout_bytes: case["max"].as_u64().unwrap(),
            codex_native_read_enabled: case["nativeRead"] == true,
            board_roots_only: case["boardRoots"] == true,
            ..DashboardOptions::new(home, &at(&folder, "state_5.sqlite"))
        };
        let loaded = CodexReader::default().load_dashboard(&options, &FileScan::untrusted(), now_ms);
        let result = loaded.map_or_else(
            |error| error.message.into(),
            |loaded| {
                let threads: Vec<Value> = loaded.threads.iter().map(|thread| thread_value(thread)).collect();
                json!([loaded.provider.message, threads])
            },
        );
        vec![(js::parse(&js::stringify(&result).replace(home, "{dir}")).unwrap(), row[1].clone())]
    });
}

/// The Codex sources of one scan share its status files, so the kept load of a home also depends on the logs of the other homes. The homes load
/// at the same time.
#[cfg_attr(windows, ignore = "the cases have the results of Linux")]
#[test]
fn two_homes_in_one_scan_give_the_threads_of_the_baseline() {
    let now_ms = js::date_parse("2026-12-22T12:00:00Z").unwrap();
    each("sharedScans", |row| {
        let folder = TempDir::new().unwrap();
        let path_of = |home: &Value, name: &Value| at(&folder, &format!("{}/{}", str(home), str(name)));
        let homes = row[0]["homes"].as_object().unwrap();
        for (home, statements) in homes {
            let dir = at(&folder, home);
            fs::create_dir(&dir).unwrap();
            let database = Connection::open(format!("{dir}/state_5.sqlite")).unwrap();
            let schema =
                "create table threads (id text, source text, title text, rollout_path, updated_at_ms integer);";
            database.execute_batch(schema).unwrap();
            for statement in statements.as_array().unwrap() {
                database.execute_batch(&str(statement).replace("{dir}", &dir)).unwrap();
            }
            drop(database);
            fs::write(format!("{dir}/session_index.jsonl"), "").unwrap();
            fs::write(format!("{dir}/.codex-global-state.json"), "{}").unwrap();
            for name in ["state_5.sqlite", "session_index.jsonl", ".codex-global-state.json"] {
                set_file_time(format!("{dir}/{name}"), 1_766_000_000_000);
            }
        }
        let reader = CodexReader::default();
        let mut got = Vec::new();
        for (index, step) in row[0]["steps"].as_array().unwrap().iter().enumerate() {
            match str(&step[0]) {
                "append" => {
                    let log = path_of(&step[1], &step[2]);
                    let mut file = File::options().create(true).append(true).open(&log).unwrap();
                    file.write_all(&bytes_of(&step[3])).unwrap();
                    set_file_time(log, 1_766_000_000_000 + index as i64 * 1000);
                }
                "remove" => _ = fs::remove_file(path_of(&step[1], &step[2])),
                _ => {
                    let change =
                        |change: &Value| FileChange { file_path: path_of(&change[0], &change[1]), index: false };
                    let changes: Vec<FileChange> = step[3].as_array().unwrap().iter().map(change).collect();
                    changes.iter().for_each(|change| reader.invalidate(Some(change)));
                    let directories = homes.keys().map(|home| at(&folder, home)).collect();
                    let state = WatchState { changes, directories, ..WatchState::default() };
                    let scan = if step[2] == true {
                        FileScan::trusted(state, Platform::CURRENT)
                    } else {
                        FileScan::untrusted()
                    };
                    let load = |home| {
                        let dir = at(&folder, home);
                        let options = DashboardOptions {
                            cache_scope: dir.clone(),
                            source_id: dir.clone(),
                            board_roots_only: true,
                            ..DashboardOptions::new(&dir, &format!("{dir}/state_5.sqlite"))
                        };
                        match reader.load_dashboard(&options, &scan, now_ms + step[1].as_i64().unwrap()) {
                            Ok(loaded) => {
                                let running: Vec<_> =
                                    loaded.threads.iter().map(|thread| thread.lifecycle_running).collect();
                                json!([loaded.provider.message, running])
                            }
                            Err(error) => error.message.into(),
                        }
                    };
                    let results: Vec<Value> = std::thread::scope(|scope| {
                        let loads: Vec<_> =
                            step[4].as_array().unwrap().iter().map(|home| scope.spawn(|| load(str(home)))).collect();
                        loads.into_iter().map(|load| load.join().unwrap()).collect()
                    });
                    got.push(results);
                }
            }
        }
        vec![(json!(got), row[1].clone())]
    });
}
