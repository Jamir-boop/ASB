//! The readers and the positions file against `fixtures/claude-cli.json`, which `fixtures/make-claude-cli.mjs` made with the baseline.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use asb_core::claude::cli::CliLoad;
use asb_core::claude::desktop::ClaudeReader;
use asb_core::claude::remote::{
    BodyKind, BodyOptions, ClaudeSources, RemoteReader, claude_remote_status, parse_claude_remote_body,
};
use asb_core::js;
use asb_core::platform::Platform::{Linux, MacOs, Windows};
use asb_core::positions::{PositionOptions, ReaderPositions, reader_sections};
use asb_core::reader::{FileScan, ReaderSource};
use asb_core::safe_file::create_private_dir;
use asb_core::thread::Thread;
#[cfg(target_os = "linux")]
use asb_core::{
    claude::desktop::DesktopLoad,
    reader::{FileChange, Loaded, ProviderStatus, SourceReader as _, WatchState},
};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::cache::{gzip, mark_folder_change};
use crate::part_claude::fixture::{set_file_time, with};
use crate::support::at;

const NOW: f64 = 1_791_381_600_000.0;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/claude-cli.json");
    let file = std::env::var("ASB_CLAUDE_CLI_VALUES").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

/// Runs `check` for each row of a table, and fails with every row whose result differs.
fn each(table: &str, check: impl Fn(&[Value]) -> Vec<(Value, Value)>) {
    let rows = VALUES[table].as_array().unwrap();
    assert!(rows.len() > 5, "{table}");
    let short = |value: &Value| js::utf16_slice(&value.to_string(), 0, Some(2500)).into_owned();
    let mut failures = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let results = check(row.as_array().unwrap());
        for (got, wanted) in results.iter().filter(|(got, wanted)| got != wanted) {
            failures.push(format!("{index}: {}\n  got    {}\n  wanted {}", short(row), short(got), short(wanted)));
        }
    }
    let count = failures.len();
    assert!(failures.is_empty(), "{table}: {count} of {}\n{}", rows.len(), failures[..count.min(8)].join("\n"));
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn number(value: f64) -> Value {
    if value.is_finite() { js::number(value) } else { js::number_text(value).into() }
}

/// Writes the files of a case. `PID` is this process.
fn place(folder: &str, files: &Value) {
    let pid = std::process::id().to_string();
    let cache_root = at(folder, "Cache/Cache_Data");
    let entry_count = || asb_core::folder::read_dir_sorted(&cache_root).map_or(0, |names| names.len());
    let before = entry_count();
    for file in files.as_array().unwrap() {
        let path = at(folder, &text(&file[0]).replace("PID", &pid));
        fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
        let bytes = if file.get(3).is_some() {
            BASE64_STANDARD.decode(text(&file[1])).unwrap()
        } else {
            text(&file[1]).replace("PID", &pid).into_bytes()
        };
        fs::write(&path, bytes).unwrap();
        // A file of 1969 has no `SystemTime` of the fixture.
        match file[2].as_f64().unwrap() {
            0.0 => {}
            at_ms if at_ms < 0.0 => asb_core::safe_file::set_file_time(&path, at_ms as i64).unwrap(),
            at_ms => set_file_time(&path, at_ms),
        }
    }
    // As in the generator: two steps in one clock tick give the folder the same times.
    if entry_count() != before {
        mark_folder_change(&cache_root);
    }
}

/// `threadView` of the generator: a default value is left out.
fn thread_view(thread: &Thread) -> Value {
    let fields = json!({
        "id": thread.id, "externalId": thread.external_id, "provider": thread.provider,
        "providerLabel": thread.provider_label, "source": thread.source, "surface": thread.surface,
        "title": thread.title, "cwd": thread.cwd, "projectName": thread.project_name, "model": thread.model,
        "reasoningEffort": thread.reasoning_effort, "archived": thread.archived,
        "createdAtMs": number(thread.created_at_ms), "updatedAtMs": number(thread.updated_at_ms),
        "canOpen": thread.can_open, "appDeepLink": thread.app_deep_link, "agentRunning": thread.agent_running,
        "agentActivityAtMs": number(thread.agent_activity_at_ms.unwrap_or(0.0)),
        "latestLifecycleKind": thread.latest_lifecycle_kind,
        "latestLifecycleAtMs": number(thread.latest_lifecycle_at_ms),
        "latestAgentFinalAtMs": number(thread.latest_agent_final_at_ms),
        "transcriptActivityAtMs": number(thread.transcript_activity_at_ms),
    });
    let rest = json!({
        "awaitingPermission": thread.awaiting_permission, "pendingToolCount": thread.pending_tool_count,
        "pendingToolAtMs": number(thread.pending_tool_at_ms), "permissionAtMs": number(thread.permission_at_ms),
        "awaitingUserInput": thread.awaiting_user_input, "liveWaitingFor": thread.live_waiting_for,
        "approvalCheckAtMs": number(thread.approval_check_at_ms), "cliProcessEnded": thread.cli_process_ended,
        "cliProcessCheckAtMs": number(thread.cli_process_check_at_ms), "cliNoTranscript": thread.cli_no_transcript,
        "embeddedSubagentCount": thread.embedded_subagent_count,
        "embeddedSubagentUpdatedAtMs": number(thread.embedded_subagent_updated_at_ms),
        "limitResetsAtMs": number(thread.limit_resets_at_ms), "cliSessionId": thread.cli_session_id,
        "priorCliSessionIds": thread.prior_cli_session_ids, "bridgeSessionIds": thread.bridge_session_ids,
        "remoteWorkerStatus": thread.remote_worker_status, "remoteSessionStatus": thread.remote_session_status,
        "remoteConnectionStatus": thread.remote_connection_status,
        "remoteEnvironmentKind": thread.remote_environment_kind,
        "remoteObservedAtMs": number(thread.remote_observed_at_ms), "readStatus": thread.read_status,
    });
    let Value::Object(fields) = with(fields, rest) else { unreachable!() };
    let is_default = |value: &Value| match value {
        Value::Bool(false) => true,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    };
    let mut view: Map<String, Value> = fields.into_iter().filter(|(_, value)| !is_default(value)).collect();
    view.insert("lifecycleRunning".into(), thread.lifecycle_running.into());
    view.insert("nativeUnread".into(), thread.native_unread.into());
    view.into()
}

fn views(threads: &[Arc<Thread>]) -> Value {
    threads.iter().map(|thread| thread_view(thread)).collect()
}

fn body_options(options: &Value) -> BodyOptions<'_> {
    BodyOptions {
        kind: if options["kind"] == "list" { BodyKind::List } else { BodyKind::Watch },
        start_cursor: options["startCursor"].as_str().unwrap_or(""),
        incomplete: options["incomplete"] == true,
        mtime_ms: options["mtimeMs"].as_f64().unwrap_or(0.0),
    }
}

#[test]
fn the_body_of_a_reply() {
    each("bodies", |row| {
        let body = BASE64_STANDARD.decode(text(&row[0])).unwrap();
        let response = parse_claude_remote_body(&body, &body_options(&row[1]));
        let view = response.map_or(Value::Null, |response| {
            let records = response.records.iter().map(|(id, session)| {
                let session = session.as_ref().map(|session| {
                    json!([
                        session.title,
                        session.project_name,
                        session.worker_status,
                        session.session_status,
                        session.connection_status,
                        session.environment_kind,
                        session.unread,
                        number(session.created_at_ms),
                        number(session.updated_at_ms),
                        number(session.event_at_ms),
                        session.status_bucket,
                    ])
                });
                json!([id, session])
            });
            json!([
                if response.kind == BodyKind::List { "list" } else { "watch" },
                response.start_cursor,
                response.last_cursor,
                number(response.observed_at_ms),
                number(response.mtime_ms),
                records.collect::<Value>(),
            ])
        });
        vec![(view, row[2].clone())]
    });
}

#[test]
fn a_body_at_a_limit() {
    each("sizes", |row| {
        let mut body = Vec::new();
        for part in row[1].as_array().unwrap() {
            let Some(part) = part.as_array() else {
                body.extend_from_slice(text(part).as_bytes());
                continue;
            };
            let count = part[1].as_u64().unwrap();
            match part.get(2).and_then(Value::as_u64) {
                None => body.extend(text(&part[0]).repeat(count as usize).into_bytes()),
                Some(step) => {
                    for index in 0..count {
                        let number = index * step % part[3].as_u64().unwrap();
                        body.extend(text(&part[0]).replace('#', &number.to_string()).into_bytes());
                    }
                }
            }
        }
        let body = match text(&row[0]) {
            "gzip" => gzip(&body),
            "zstd" => zstd::encode_all(body.as_slice(), 1).unwrap(),
            _ => body,
        };
        let response = parse_claude_remote_body(&body, &body_options(&row[2]));
        let view = response.map_or(Value::Null, |response| {
            let ids: Vec<&str> = response.records.keys().map(String::as_str).collect();
            let digest: String = Sha256::digest(ids.join("\n")).iter().map(|byte| format!("{byte:02x}")).collect();
            json!([ids.len(), ids.first(), ids.last(), digest, number(response.observed_at_ms)])
        });
        vec![(view, row[3].clone())]
    });
}

#[test]
fn the_sessions_of_a_cache_folder() {
    each("caches", |steps| {
        let folder = TempDir::new().unwrap();
        let app_dir = folder.path().to_str().unwrap();
        let reader = RemoteReader::default();
        let load = |step: &Value| {
            place(app_dir, &step[0]);
            let load = reader.load(app_dir, Linux, &FileScan::untrusted(), NOW).unwrap();
            (json!([views(&load.threads), load.is_partial]), step[1].clone())
        };
        steps.iter().map(load).collect()
    });
}

#[test]
fn the_state_of_a_remote_session() {
    each("states", |row| {
        let field = |key: &str| text(&row[0][key]).to_owned();
        let thread = Thread {
            remote_observed_at_ms: row[0]["remoteObservedAtMs"].as_f64().unwrap(),
            remote_environment_kind: field("remoteEnvironmentKind"),
            remote_session_status: field("remoteSessionStatus"),
            remote_connection_status: field("remoteConnectionStatus"),
            remote_worker_status: field("remoteWorkerStatus"),
            ..Thread::default()
        };
        let status = claude_remote_status(&thread, NOW);
        vec![(json!([status.state, status.reason]), row[1].clone())]
    });
}

#[test]
#[cfg_attr(windows, ignore = "the cases have the results of Linux")]
fn the_rows_of_the_cli_sessions() {
    each("cli", |row| {
        let folder = TempDir::new().unwrap();
        let home = folder.path().to_str().unwrap();
        place(home, &row[0]);
        let options = &row[1];
        let ids = options["desktopSessionIds"].as_array().map_or(&[][..], Vec::as_slice);
        let desktop_session_ids: HashSet<String> = ids.iter().map(|id| text(id).to_owned()).collect();
        let source = ReaderSource { projects_dir: at(home, "projects"), ..ReaderSource::default() };
        let scan = FileScan::untrusted();
        let mut load = CliLoad::new(&source, &desktop_session_ids, &scan, NOW);
        load.platform = if options["platform"] == "darwin" { MacOs } else { Windows };
        if let Some(max_count) = options["maxCount"].as_u64() {
            load.max_count = max_count as usize;
        }
        let loaded = ClaudeReader::default().load_cli_threads(&load);
        vec![(views(&loaded.threads), row[2].clone())]
    });
}

#[cfg(target_os = "linux")]
#[test]
fn the_rows_and_the_state_of_one_source() {
    let own = format!("sessions/{}.json", std::process::id());
    let start = asb_core::process::process_start(std::process::id()).unwrap();
    each("sources", |row| {
        let folder = TempDir::new().unwrap();
        let app_dir = folder.path().to_str().unwrap().to_owned();
        place(&app_dir, &row[0]);
        // A live record has the real start of this process.
        if let Ok(record) = fs::read_to_string(at(&app_dir, &own)) {
            let mut record: Value = js::parse(&record).unwrap();
            record["procStart"] = start.as_str().into();
            fs::write(at(&app_dir, &own), record.to_string()).unwrap();
        }
        let source =
            ReaderSource { projects_dir: at(&app_dir, "projects"), data_dir: app_dir, ..ReaderSource::default() };
        let scan = FileScan::untrusted();
        let load = DesktopLoad { max_count: 5000, strict_metadata_read: true, ..DesktopLoad::new(&source, &scan, NOW) };
        let view = match ClaudeSources::default().load_threads(&load) {
            Err(error) => error.code.unwrap_or_else(|| "error".into()).into(),
            Ok(loaded) => source_view(&loaded),
        };
        vec![(view, row[1].clone())]
    });
}

/// `sourceView` of the generator.
#[cfg(target_os = "linux")]
fn source_view(loaded: &Loaded) -> Value {
    let threads: Value = loaded.threads.iter().map(|thread| json!([thread.source, thread.id])).collect();
    let provider = &loaded.provider;
    let status = match provider.status {
        ProviderStatus::Ready => "ready",
        ProviderStatus::Warning => "warning",
        ProviderStatus::Error => "error",
        ProviderStatus::Missing => "missing",
        ProviderStatus::Desktop => "desktop",
    };
    let counts = [provider.thread_count, provider.metadata_read_errors];
    json!([threads, provider.installed, status, provider.message, counts[0], counts[1]])
}

/// The steps of the generator, with one scan after each.
#[cfg(target_os = "linux")]
#[test]
fn the_loads_that_a_source_keeps_between_its_scans() {
    let check = |row: &[Value]| {
        let folder = TempDir::new().unwrap();
        let root = folder.path().to_str().unwrap().to_owned();
        let session = |index: usize| {
            let id = format!("local_00000000-0000-4000-8000-00000000000{index}");
            let session = json!({
                "sessionId": id, "cliSessionId": format!("cli-{index}"), "title": format!("Desktop {index}"),
                "lastActivityAt": NOW as usize - index,
            });
            let file = format!("home/app/claude-code-sessions/{id}.json");
            place(&root, &json!([[file, session.to_string(), NOW as usize - index]]));
            at(&root, &file)
        };
        let end = json!({
            "type": "assistant", "timestamp": js::to_iso_string(NOW - 1000.0).unwrap(), "cwd": "/work/cli",
            "entrypoint": "cli", "message": { "model": "claude-a", "stop_reason": "end_turn", "content": "Done." },
        });
        place(&root, &json!([["projects/project/a.jsonl", format!("{end}\n"), NOW]]));
        session(1);
        let mut source = ReaderSource {
            id: "claude-desktop-code".into(),
            settings: "plain".into(),
            data_dir: at(&root, "home/app"),
            projects_dir: at(&root, "projects"),
            cache_scope: "the source".into(),
        };
        let sources = ClaudeSources::default();
        let (mut total, mut is_on) = (1, true);
        let mut scan_after = |step: &str| {
            let (home, away) = (at(&root, "home"), at(&root, "away"));
            let mut changes = Vec::new();
            match step {
                "new" => {
                    total += 1;
                    changes.push(FileChange { file_path: session(total), index: true });
                    sources.invalidate(changes.first());
                }
                "break" => {
                    fs::rename(&home, away).unwrap();
                    fs::write(home, "").unwrap();
                }
                "restore" => {
                    fs::remove_file(&home).unwrap();
                    fs::rename(away, home).unwrap();
                }
                "forget" => sources.invalidate(None),
                "color" | "plain" => source.settings = step.into(),
                "off" | "on" => is_on = step == "on",
                _ => {}
            }
            // What the engine does at the start of a scan.
            let is_away = step == "away";
            let sources_on = if is_on && !is_away { std::slice::from_ref(&source) } else { &[] };
            sources.retain_sources(sources_on);
            sources.retain_kept_loads(if is_away { &[] } else { std::slice::from_ref(&source.id) });
            if sources_on.is_empty() {
                return if is_away { "away" } else { "disabled" }.into();
            }
            let scan = if matches!(step, "full" | "forget") {
                FileScan::untrusted()
            } else {
                let recursive = vec![root.clone()];
                FileScan::trusted(WatchState { changes, recursive, ..WatchState::default() }, Linux)
            };
            match sources.load(&source, &scan, NOW as i64) {
                Ok(loaded) => source_view(&loaded),
                Err(error) => if error.is_missing() { "missing" } else { "error" }.into(),
            }
        };
        let results: Value = row[0].as_array().unwrap().iter().map(|step| scan_after(text(step))).collect();
        vec![(results, row[1].clone())]
    };
    each("kept", check);
    each("keptSettings", check);
}

/// The bytes that 1.26.0 writes after a load of the same file.
#[test]
fn the_positions_file_after_a_load_and_a_save() {
    each("positions", |row| {
        let folder = TempDir::new().unwrap();
        let file = at(&folder, "readers/positions.json");
        create_private_dir(at(&folder, "readers")).unwrap();
        write_private(&file, text(&row[0]));
        let logs = Arc::new(Mutex::new(Vec::new()));
        let log = logs.clone();
        let mut options = PositionOptions::new(&file, || Some(vec![0xa1; 32]));
        options.now_ms = Box::new(|| NOW as i64);
        options.log = Box::new(move |line| log.lock().unwrap().push(Value::from(line)));
        if let Some(limit) = row[1].as_u64() {
            options.max_file_bytes = limit;
        }
        let positions = ReaderPositions::new(options, reader_sections(&Default::default(), &ClaudeSources::default()));
        positions.ready();
        positions.flush();
        let logs = logs.lock().unwrap().clone();
        vec![(fs::read_to_string(&file).unwrap().into(), row[2].clone()), (logs.into(), row[3].clone())]
    });
}

fn write_private(file: &str, text: &str) {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file).unwrap().write_all(text.as_bytes()).unwrap();
}
