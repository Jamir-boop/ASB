//! The two OpenCode modules and the Pi reader against `fixtures/opencode-pi.json`, which `fixtures/make-opencode-pi.mjs` made with the
//! baseline modules.

use std::sync::{Arc, LazyLock, Mutex};

use asb_core::js::{self, Lossless};
use asb_core::opencode::kitty::open_code_window_title;
use asb_core::opencode::rows::{OpenCodeReader, open_code_bridge_id, open_code_model};
use asb_core::pi::PiRecord;
use asb_core::reader::{Loaded, ProviderState, ProviderStatus};
use asb_core::sqlite::query_sqlite_json;
use asb_core::thread::{Thread, ThreadStatus};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::at;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/opencode-pi.json");
    let file = std::env::var("ASB_OPENCODE_PI").unwrap_or_else(|_| default.into());
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
});

fn rows(table: &str) -> &'static [Value] {
    let rows = VALUES[table].as_array().unwrap();
    assert!(rows.len() > 3, "{table}");
    rows
}

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// The number, with 0 for `null`: `Number(time || 0)`.
fn ms(value: &Value) -> f64 {
    if value.is_null() { 0.0 } else { value.as_f64().unwrap() }
}

/// A thread of the baseline. An unknown key is an error.
fn thread_of(value: &Value) -> Thread {
    let mut thread = Thread::default();
    for (key, value) in value.as_object().unwrap() {
        let text = || str(value).to_owned();
        let flag = || value.as_bool().unwrap();
        let count = || u32::try_from(value.as_u64().unwrap()).unwrap();
        match key.as_str() {
            "id" => thread.id = text(),
            "externalId" => thread.external_id = text(),
            "provider" => thread.provider = text(),
            "providerLabel" => thread.provider_label = text(),
            "source" => thread.source = text(),
            "surface" => thread.surface = text(),
            "title" => thread.title = text(),
            "cwd" => thread.cwd = text(),
            "projectName" => thread.project_name = text(),
            "model" => thread.model = text(),
            "archived" => thread.archived = flag(),
            "createdAtMs" => thread.created_at_ms = ms(value),
            "updatedAtMs" => thread.updated_at_ms = ms(value),
            "transcriptActivityAtMs" => thread.transcript_activity_at_ms = ms(value),
            "embeddedSubagentCount" => thread.embedded_subagent_count = count(),
            "lifecycleRunning" => thread.lifecycle_running = Some(flag()),
            "agentStartedAtMs" => thread.agent_started_at_ms = ms(value),
            "agentActivityAtMs" => thread.agent_activity_at_ms = value.as_f64(),
            "latestLifecycleKind" => thread.latest_lifecycle_kind = text(),
            "latestLifecycleAtMs" => thread.latest_lifecycle_at_ms = ms(value),
            "latestTaskEndedAtMs" => thread.latest_task_ended_at_ms = ms(value),
            "limitStopped" => thread.limit_stopped = flag(),
            "limitStoppedAtMs" => thread.limit_stopped_at_ms = ms(value),
            "nativeUnread" => thread.native_unread = value.as_bool(),
            "readStatus" => thread.read_status = text(),
            "backgroundCommands" => thread.background_commands = count(),
            "backgroundAgents" => thread.background_agents = count(),
            "backgroundCheckAtMs" => thread.background_check_at_ms = ms(value),
            "canOpen" => thread.can_open = flag(),
            "canFocus" => thread.can_focus = flag(),
            "live" => thread.live = flag(),
            "cliProcessCheckAtMs" => thread.cli_process_check_at_ms = ms(value),
            "sessionFile" => thread.pi_session_file = Some(text()),
            "piStatus" => {
                let state = ["working", "idle", "unknown"].into_iter().find(|state| value["state"] == *state).unwrap();
                thread.pi_status = Some(ThreadStatus { state, reason: str(&value["reason"]).to_owned() });
            }
            _ => panic!("{key}"),
        }
    }
    thread
}

fn provider_of(value: &Value) -> ProviderState {
    let status = match str(&value["status"]) {
        "ready" => ProviderStatus::Ready,
        "warning" => ProviderStatus::Warning,
        "missing" => ProviderStatus::Missing,
        status => panic!("{status}"),
    };
    ProviderState {
        installed: value["installed"].as_bool().unwrap(),
        status,
        message: str(&value["message"]).to_owned(),
        thread_count: value["threadCount"].as_u64().map(|count| count as usize),
        ..ProviderState::default()
    }
}

/// Compares each thread, so that a failure shows only the first one that differs.
fn assert_threads<'a>(got: impl ExactSizeIterator<Item = &'a Thread>, wanted: &Value, context: &str) {
    let wanted = list(wanted);
    assert_eq!(got.len(), wanted.len(), "{context}");
    for (got, wanted) in got.zip(wanted) {
        assert_eq!(*got, thread_of(wanted), "{context}");
    }
}

#[test]
fn open_code_ids_models_and_window_titles() {
    for row in rows("bridgeIds") {
        assert_eq!(open_code_bridge_id(str(&row[0])), str(&row[1]), "{row}");
    }
    for row in rows("models") {
        assert_eq!(open_code_model(str(&row[0])), str(&row[1]), "{row}");
    }
    for row in rows("windowTitles") {
        let title = js::stringify_lossless(&Lossless::from(open_code_window_title(str(&row[0]))));
        assert_eq!(title, str(&row[1]), "{row}");
    }
}

#[test]
fn open_code_databases() {
    let statement_texts: Vec<&str> = rows("statements").iter().map(str).collect();
    for (index, case) in rows("openCode").iter().enumerate() {
        let folder = TempDir::new().unwrap();
        Connection::open(at(&folder, "opencode.db")).unwrap().execute_batch(str(&case["sql"])).unwrap();
        let statements: Arc<Mutex<Vec<String>>> = Arc::default();
        let mut reader = OpenCodeReader::new("");
        let kept = statements.clone();
        reader.query = Box::new(move |file, sql| {
            kept.lock().unwrap().push(sql.to_owned());
            query_sqlite_json(file, sql)
        });
        let mut wanted_threads = &Value::Null;
        for (load, wanted) in list(&case["results"]).iter().enumerate() {
            let context = format!("openCode {index}, load {load}\n{}", str(&case["sql"]));
            let now_ms = wanted["nowMs"].as_i64().unwrap();
            let max_count = match &wanted["maxCount"] {
                Value::String(text) => js::parse_int(text) as i64,
                count => count.as_i64().unwrap(),
            };
            let result = reader.load_sessions(folder.path().to_str().unwrap(), "", now_ms, max_count);
            let since = (now_ms - 24 * 60 * 60 * 1000).to_string();
            let mut ran: Vec<String> =
                statements.lock().unwrap().drain(..).map(|sql| sql.replace(&since, "<since>")).collect();
            let wanted_statements: Vec<&str> = list(&wanted["statements"])
                .iter()
                .map(|index| statement_texts[index.as_u64().unwrap() as usize])
                .collect();
            if !wanted["threads"].is_null() {
                wanted_threads = &wanted["threads"];
            }
            if wanted["error"].is_string() {
                assert!(result.is_err(), "{context}");
                // The baseline starts all its queries together, and an error here stops the later ones.
                ran.extend(wanted_statements.iter().skip(ran.len()).map(|sql| (*sql).to_owned()));
                assert_eq!(ran, wanted_statements, "{context}");
                continue;
            }
            let Loaded { provider, threads } = result.unwrap();
            assert_eq!(ran, wanted_statements, "{context}");
            assert_eq!(provider, provider_of(&wanted["provider"]), "{context}");
            assert_threads(threads.iter().map(|thread| &**thread), wanted_threads, &context);
        }
    }
}

/// The entry D-35: the other sessions have the values of the baseline, and the column has the text form of its value.
#[test]
fn open_code_columns_that_are_no_text() {
    for case in rows("openCodeDamaged") {
        let (column, value) = (str(&case[0]), str(&case[1]));
        let folder = TempDir::new().unwrap();
        Connection::open(at(&folder, "opencode.db")).unwrap().execute_batch(str(&case[2])).unwrap();
        let now_ms = js::date_parse("2026-12-17T12:00:00Z").unwrap();
        let loaded = OpenCodeReader::new("").load_sessions(folder.path().to_str().unwrap(), "", now_ms, 5000).unwrap();
        assert_eq!(loaded.provider, provider_of(&case[3]), "{column} {value}");
        let wanted = list(&case[4]);
        assert_eq!((loaded.threads.len(), wanted.len()), (3, 3), "{column} {value}");
        for (thread, wanted) in loaded.threads.iter().zip(wanted) {
            if !wanted.is_null() {
                assert_eq!(**thread, thread_of(wanted), "{column} {value}");
                continue;
            }
            let text = match value {
                "null" => "",
                "x'6161'" => "97,97",
                number => number,
            };
            let got = match column {
                "id" => {
                    assert_eq!(thread.id, thread.external_id);
                    &thread.id
                }
                "directory" => &thread.cwd,
                "title" if text.is_empty() => {
                    assert_eq!(thread.title, "slug-ses_x");
                    continue;
                }
                _ => &thread.title,
            };
            assert_eq!(got, text, "{column} {value}");
        }
    }
}

#[test]
fn pi_records() {
    for row in rows("validRecords") {
        assert_eq!(json!(PiRecord::parse(&row[0], str(&row[1])).is_some()), row[2], "{row}");
    }
}

/// A folder that is not there, and a file in its place.
#[cfg(unix)]
#[test]
fn folder_errors() {
    let folder = TempDir::new().unwrap();
    std::fs::write(at(&folder, "file"), "").unwrap();
    let pi = unix::pi_reader(&folder, asb_core::platform::Platform::Linux);
    for row in rows("errors") {
        let data_dir = at(&folder, str(&row[1]));
        let result = match str(&row[0]) {
            "pi" => pi.load_sessions(&data_dir, 0, 500),
            _ => OpenCodeReader::new("").load_sessions(&data_dir, "", 0, 0),
        };
        match (result, &row[2]) {
            (Ok(loaded), provider) => {
                assert_eq!(loaded, Loaded { provider: provider_of(provider), threads: Vec::new() }, "{row}");
            }
            (Err(error), wanted) => {
                let message = error.message.replace(folder.path().to_str().unwrap(), "<d>");
                assert_eq!(json!([error.code, message]), *wanted, "{row}");
            }
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::cell::RefCell;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    use asb_core::focus::KittyTarget;
    use asb_core::opencode::kitty::{
        OpenCodeWindow, ShownTui, WantedSession, find_open_code_kitty_window, open_code_terminal_sessions,
    };
    use asb_core::opencode::rows::default_open_code_state_dir;
    use asb_core::pi::{PiReader, pi_agent_dir, pi_records_dir, pi_sessions_dir};
    use asb_core::platform::{Env, Platform};
    use asb_core::thread::Field;
    use base64::prelude::{BASE64_STANDARD, Engine as _};

    use super::*;
    use crate::part_opencode_pi::{set_file_time, write_file};

    fn decode(value: &Value) -> Vec<u8> {
        BASE64_STANDARD.decode(str(value)).unwrap()
    }

    /// The process folder of a case.
    fn make_proc(proc_dir: &str, processes: &Value) {
        for process in list(processes) {
            let file = |name: &str| at(proc_dir, &format!("{}/{name}", str(&process["name"])));
            fs::create_dir_all(file("")).unwrap();
            if let Some(stat) = process["stat"].as_str() {
                fs::write(file("stat"), stat).unwrap();
            }
            if process["cmdline"].is_string() {
                fs::write(file("cmdline"), decode(&process["cmdline"])).unwrap();
            }
            if process["environ"].is_string() {
                let mut environ = vec![b'x'; process["padding"].as_u64().unwrap_or(0) as usize];
                environ.extend(decode(&process["environ"]));
                fs::write(file("environ"), environ).unwrap();
            }
            if let Some(cwd) = process["cwd"].as_str() {
                symlink(cwd, file("cwd")).unwrap();
            }
        }
    }

    #[test]
    fn open_code_windows() {
        for (index, case) in rows("kitty").iter().enumerate() {
            let folder = TempDir::new().unwrap();
            let proc_dir = at(&folder, "proc");
            make_proc(&proc_dir, &case["processes"]);
            let calls: RefCell<Vec<String>> = RefCell::default();
            let exec = |args: &[&str]| {
                calls.borrow_mut().push(args.join(" "));
                case["replies"][args[2]].as_str().map(str::to_owned).ok_or(())
            };
            let scan = &case["scan"];
            let sessions = open_code_terminal_sessions(&proc_dir, exec);
            let mut ids: Vec<&str> = sessions.ids.iter().map(String::as_str).collect();
            ids.sort_unstable();
            assert_eq!(json!(ids), scan["ids"], "kitty {index}");
            let shown = sessions.shown.iter();
            let shown: Vec<Value> =
                shown.map(|ShownTui { pid, cwd, title }| json!({ "pid": pid, "cwd": cwd, "title": title })).collect();
            assert_eq!(json!(shown), scan["shown"], "kitty {index}");
            assert_eq!(json!(calls.take()), scan["calls"], "kitty {index}");
            for search in list(&case["found"]) {
                let session = WantedSession {
                    id: str(&search["id"]),
                    title: str(&search["title"]),
                    cwd: str(&search["cwd"]),
                    matched_pid: match search.get("matchedPid") {
                        None => Field::Absent,
                        Some(Value::Null) => Field::Null,
                        Some(pid) => Field::Value(pid.as_u64().unwrap() as u32),
                    },
                };
                let window = find_open_code_kitty_window(&session, &proc_dir, exec);
                let window = window.map(|OpenCodeWindow { pid, args, target, kitty_pid }| {
                    let KittyTarget { listen_on, window_id } = target;
                    json!({ "pid": pid, "args": args, "listenOn": listen_on, "windowId": window_id, "kittyPid": kitty_pid })
                });
                assert_eq!(json!(window), search["window"], "kitty {index}: {session:?}");
                assert_eq!(json!(calls.take()), search["calls"], "kitty {index}: {session:?}");
            }
        }
    }

    #[test]
    fn folders() {
        const HOME: &str = "/home/someone";
        for row in rows("folders") {
            let env: Env =
                row[0].as_object().unwrap().iter().map(|(name, value)| (name.clone(), str(value).to_owned())).collect();
            let got = [
                pi_agent_dir(&env, HOME).unwrap(),
                pi_sessions_dir(&env, HOME).unwrap(),
                pi_records_dir(&env, HOME, Platform::Linux),
                default_open_code_state_dir(&env, HOME),
            ];
            let cwd = asb_core::path::current_dir().unwrap();
            let wanted: Vec<String> = list(row)[1..].iter().map(|value| str(value).replace("<cwd>", &cwd)).collect();
            assert_eq!(got[..], wanted, "{row}");
        }
    }

    /// A reader with the folders `records` and `proc` in `folder`. Only the processes 4242 and 2 run.
    pub fn pi_reader(folder: &TempDir, platform: Platform) -> PiReader {
        let mut reader = PiReader::new(&Env::new(), "/nowhere", platform);
        reader.records_dir = at(folder, "records");
        reader.proc_dir = at(folder, "proc");
        reader.start_of = Box::new(|pid| [2, 4242].contains(&pid).then(|| "777".to_owned()));
        reader
    }

    #[test]
    fn pi_folders() {
        let processes = json!([
            { "name": "4242", "stat": "4242 (pi) S 300 1 1 0 -1 0 0\n" },
            { "name": "300", "stat": "300 (kitty) S 1 1 1 0 -1 0 0\n" },
            { "name": "2", "stat": "2 (pi) S 1 1 1 0 -1 0 0\n" },
        ]);
        for (index, case) in rows("pi").iter().enumerate() {
            let folder = TempDir::new().unwrap();
            let data_dir = at(&folder, "sessions");
            fs::create_dir_all(&data_dir).unwrap();
            make_proc(&at(&folder, "proc"), &processes);
            for (root, files) in [("sessions", &case["files"]), ("records", &case["records"])] {
                for file in list(files) {
                    let path = at(&folder, &format!("{root}/{}", str(&file[0])));
                    write_file(&path, file[1].as_str().map_or_else(|| decode(&file[1][0]), |text| text.into()));
                    set_file_time(&path, file[2].as_f64().unwrap());
                }
            }
            for link in list(&case["links"]) {
                symlink(str(&link[1]), at(&data_dir, str(&link[0]))).unwrap();
            }
            let platform = if case["platform"] == "win32" { Platform::Windows } else { Platform::Linux };
            let mut reader = pi_reader(&folder, platform);
            let searches = Arc::new(AtomicU64::new(0));
            let (count, wt) = (searches.clone(), case["wt"].as_str().map(str::to_owned));
            reader.find_executable = Box::new(move |name| {
                count.fetch_add(1, Ordering::Relaxed);
                Ok(wt.clone().filter(|_| name == "wt"))
            });
            for (load, wanted) in list(&case["results"]).iter().enumerate() {
                let context = format!("pi {index}, load {load}");
                let now_ms = wanted["nowMs"].as_i64().unwrap();
                let max_count = wanted["maxCount"].as_u64().unwrap() as usize;
                let Loaded { provider, threads } = reader.load_sessions(&data_dir, now_ms, max_count).unwrap();
                assert_eq!(provider, provider_of(&wanted["provider"]), "{context}");
                assert_eq!(searches.swap(0, Ordering::Relaxed), wanted["searches"], "{context}");
                let threads: Vec<Thread> = threads
                    .iter()
                    .map(|thread| {
                        let mut thread = Thread::clone(thread);
                        let file = thread.pi_session_file.take().unwrap();
                        thread.pi_session_file = Some(file.strip_prefix(&format!("{data_dir}/")).unwrap().to_owned());
                        thread
                    })
                    .collect();
                assert_threads(threads.iter(), &wanted["threads"], &context);
            }
        }
    }
}
