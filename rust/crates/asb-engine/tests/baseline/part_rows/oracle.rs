//! The board, the app sources, the session references, the loader, and the watched folders against `fixtures/board-rows.json`, which
//! `fixtures/make-board-rows.mjs` made with the baseline.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::LazyLock;

use asb_core::claude::desktop::ClaudeReader;
use asb_core::claude::registry::LiveRecord;
#[cfg(unix)]
use asb_core::claude::remote::RemoteReader;
use asb_core::js::Lossless;
use asb_core::references::ReferenceType;
use asb_core::row::RowHidden;
#[cfg(unix)]
use asb_core::sources::{AppSourceRegistry, ProviderEntry, RegistryOptions, SourceError, app_sources_revision};
use asb_core::sqlite;
use asb_core::thread::Field;
use asb_engine::targets::{
    Caller, CallerSkills, GroupMember, ListedPeer, ReferenceContext, Refusal, Registry, Send, TargetIo,
    bind_local_target, bind_member_target, member_target, references_for_list, resolve_session_reference,
};
#[cfg(unix)]
use asb_engine::watch_paths::{WatchOptions, source_watch_paths};
#[cfg(unix)]
use regex::Regex;
#[cfg(unix)]
use rusqlite::Connection;
use serde::Serialize;

use super::*;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-rows.json");
    let file = std::env::var("ASB_BOARD_VALUES").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

/// Runs `check` for each case of a table, and fails with the first different value of each case.
fn each(table: &str, check: impl Fn(usize, &Value) -> Result<(), String>) {
    let cases = VALUES[table].as_array().unwrap();
    assert!(cases.len() > 2, "{table}");
    let failures: Vec<String> = cases
        .iter()
        .enumerate()
        .filter_map(|(index, case)| check(index, case).err().map(|error| format!("{index}: {error}")))
        .collect();
    let count = failures.len();
    assert!(failures.is_empty(), "{table}: {count} of {}\n{}", cases.len(), failures[..count.min(8)].join("\n"));
}

/// The two texts from shortly before their first difference.
fn same(place: impl std::fmt::Display, got: &str, wanted: &str) -> Result<(), String> {
    if got == wanted {
        return Ok(());
    }
    let start = got.chars().zip(wanted.chars()).take_while(|(a, b)| a == b).count().saturating_sub(80);
    let part = |text: &str| text.chars().skip(start).take(400).collect::<String>();
    Err(format!("{place}\n  got    {}\n  wanted {}", part(got), part(wanted)))
}

fn same_value(place: impl std::fmt::Display, got: &Value, wanted: &Value) -> Result<(), String> {
    if got == wanted { Ok(()) } else { same(place, &js::stringify(got), &js::stringify(wanted)) }
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("{value}"))
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap_or_else(|| panic!("{value}"))
}

fn strings(value: &Value) -> Vec<String> {
    list(value).iter().map(|item| str(item).to_owned()).collect()
}

/// The hidden fields under the descriptions of their Symbols, in alphabetical order. A field that the baseline does not set is left out.
fn hidden(row: &Row) -> String {
    let RowHidden {
        terminal_pid,
        question_at_ms,
        action_at_ms,
        question_text,
        discard_task,
        source_dir,
        shared_cli,
        cli_session_ids,
        wake_launch,
        agy_transcript_path,
        pi_session_file,
        mcode_history_file,
        pi_live,
        next_step,
        real_question,
        question_sessions,
        approval_sessions,
        question_wait_sessions,
        opencode_approval_sessions,
        opencode_question_sessions,
        ..
    } = &row.hidden;
    let flag = |is_set: &bool| is_set.then_some(json!(true));
    let ids = |ids: &Vec<String>| (!ids.is_empty()).then(|| json!(ids));
    let mut fields = vec![
        ("ASB Claude CLI session IDs", cli_session_ids.as_ref().map(|ids| json!(ids))),
        ("ASB shared CLI session", flag(shared_cli)),
        ("ASB session store", source_dir.as_ref().map(|folder| json!(folder))),
        ("ASB question timestamp", Some(js::number(*question_at_ms))),
        ("ASB required action timestamp", Some(js::number(*action_at_ms))),
        ("ASB question text", question_text.as_ref().map(|text| json!(text))),
        ("ASB agy transcript path", agy_transcript_path.as_ref().map(|file| json!(file))),
        ("piSessionFile", pi_session_file.as_ref().map(|file| json!(file))),
        ("piLive", flag(pi_live)),
        ("mcodeHistoryFile", mcode_history_file.as_ref().map(|file| json!(file))),
        ("ASB pending real AskUserQuestion", flag(real_question)),
        ("ASB pending question sessions", ids(question_sessions)),
        ("ASB pending approval sessions", ids(approval_sessions)),
        ("ASB question wait sessions", ids(question_wait_sessions)),
        ("ASB pending OpenCode approval sessions", ids(opencode_approval_sessions)),
        ("ASB pending OpenCode question sessions", ids(opencode_question_sessions)),
    ];
    fields.push(match terminal_pid {
        Field::Absent => ("", None),
        Field::Null => ("Matched OpenCode TUI", Some(Value::Null)),
        Field::Value(pid) => ("Matched OpenCode TUI", Some(json!(pid))),
    });
    let task = discard_task.as_ref().unwrap();
    let [at_ms, start, end] = [task.at_ms, task.root_start_ms, task.root_end_ms].map(js::number);
    let task = json!({ "atMs": at_ms, "kind": task.kind, "rootStart": start, "rootEnd": end });
    fields.push(("ASB discard task signals", Some(task)));
    let launch = wake_launch.as_ref();
    let launch = launch.map(|launch| json!({ "permissionMode": launch.permission_mode, "model": launch.model }));
    fields.push(("ASB Claude Desktop wake launch", launch));
    let mut texts: Vec<(&str, String)> =
        fields.into_iter().filter_map(|(name, value)| Some((name, js::stringify(&value?)))).collect();
    texts.extend(next_step.as_ref().map(|card| ("ASB next-step question", js::stringify_lossless(card))));
    texts.sort();
    let texts: Vec<String> = texts.into_iter().map(|(name, text)| format!("{}:{text}", json!(name))).collect();
    format!("{{{}}}", texts.join(","))
}

/// The hidden fields of a row of the fixture. An empty list of sessions counts as none.
fn wanted_hidden(text: &Value) -> String {
    let mut text = str(text).to_owned();
    for name in ["pending question", "pending approval", "question wait"] {
        text = text
            .replace(&format!("\"ASB {name} sessions\":[],"), "")
            .replace(&format!(",\"ASB {name} sessions\":[]"), "");
    }
    text
}

/// The parts of a board that both the scans of a list and the scans of the loader compare.
fn same_board(board: &Board, wanted: &Value, home: &str) -> Result<(), String> {
    let place = |text: String| if home.is_empty() { text } else { text.replace(home, "<home>") };
    // `null` stands for `undefined` until the tracker sets the field.
    let json = place(board.to_json()).replace(r#""actionRequired":null,"#, "");
    same("the board", &json, str(&wanted["board"]))?;
    for (row, wanted) in board.threads.iter().zip(list(&wanted["hidden"])) {
        same(format!("the hidden fields of {}", row.text(key::ID)), &place(hidden(row)), &wanted_hidden(wanted))?;
    }
    same_value("the next check", &js::number(board.hidden.next_status_check_at_ms), &wanted["nextCheck"])?;
    let keys = &board.hidden.message_keys;
    let by_row: Vec<_> = keys.keys_by_row.iter().map(|(row, keys)| json!([row, keys])).collect();
    let unresolved: Vec<_> = keys
        .unresolved
        .iter()
        .map(|part| json!({ "to": part.to, "from": part.from, "atMs": js::number(part.at_ms) }))
        .collect();
    let keys = json!({ "keysByRow": by_row, "ambiguous": keys.ambiguous, "unresolved": unresolved });
    // The baseline lists two sessions of one Claude folder with the same time in the order in which their reads end.
    let sorted = |keys: &Value| {
        let mut keys = keys.clone();
        if !home.is_empty() {
            keys["keysByRow"].as_array_mut().unwrap().sort_by_key(Value::to_string);
        }
        keys
    };
    same_value("the message keys", &sorted(&keys), &sorted(&wanted["keys"]))
}

#[test]
fn the_scans_of_a_list_with_one_row_cache() {
    let claude = ClaudeReader::default();
    claude.use_question_text(true);
    claude.parse_signals(str(&VALUES["transcript"])).unwrap();
    let next_step = |thread: &Thread| claude.next_step_question(thread);
    each("boards", |_, case| {
        let machine = Machine {
            machine_id: str(&case["machine"]["machineId"]).to_owned(),
            name: str(&case["machine"]["machineName"]).to_owned(),
        };
        let mut state = RowState::default();
        for (number, scan) in list(&case["scans"]).iter().enumerate() {
            let options = BuildOptions {
                now_ms: scan["now"].as_f64().unwrap(),
                machine: &machine,
                has_open_code_programs: scan["programs"] == true,
                rune_scheme: scan["rune"].as_str(),
                next_step: &next_step,
            };
            let board = build_switchboard_dashboard(&threads_of(&scan["threads"]), vec![], &options, &mut state);
            let of_scan = |error| format!("scan {number}: {error}");
            same_board(&board, scan, "").map_err(of_scan)?;
            let lookup: Vec<_> = board.row_key_lookup().iter().map(|(key, row)| json!([key, row])).collect();
            same_value("the lookup", &json!(lookup), &scan["lookup"]).map_err(of_scan)?;
            let titles = board.session_titles();
            let apps = ["codex", "claude", "opencode", "antigravity", "pi", "mcode"];
            let of_key =
                |key: &Value| apps.map(|app| (app, str(&key[0]).to_owned(), titles.title_of(app, str(&key[0]))));
            let titles = lookup.iter().flat_map(of_key).filter(|(_, _, title)| !title.is_empty());
            same_value("the titles", &json!(titles.collect::<Vec<_>>()), &scan["titles"]).map_err(of_scan)?;
        }
        Ok(())
    });
}

/// The folder of a registry case, and the random IDs of its new profiles in the order in which they came.
#[cfg(unix)]
struct RegistryHome {
    folder: TempDir,
    new_ids: RefCell<Vec<String>>,
}

#[cfg(unix)]
impl RegistryHome {
    fn new(has_personal: bool) -> Self {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let home = Self { folder: TempDir::new().unwrap(), new_ids: RefCell::default() };
        let program = |name: &str, text: &str, mode: u32| {
            write(&home.at(name), text);
            fs::set_permissions(home.at(name), fs::Permissions::from_mode(mode)).unwrap();
        };
        for name in ["stores/a", "stores/b", "stores/c", "stores/\u{fffd}", "data", "bin/codex-folder"] {
            fs::create_dir_all(home.at(name)).unwrap();
        }
        for name in ["chatgpt", "codex-two", "claude.sh", "Claude", "firefox"] {
            program(&format!("bin/{name}"), "#!/bin/sh\n", 0o755);
        }
        program("bin/codex-plain", "#!/bin/sh\n", 0o644);
        symlink("codex-two", home.at("bin/codex-link")).unwrap();
        symlink("firefox", home.at("bin/claude-link-bad")).unwrap();
        write(&home.at("stores/a/state_5.sqlite"), "made-up");
        symlink(home.at("stores/a/state_5.sqlite"), home.at("stores/b/state_5.sqlite")).unwrap();
        symlink("c", home.at("stores/link-c")).unwrap();
        if has_personal {
            write(&home.at(".codex-personal/state_5.sqlite"), "made-up");
            program(".local/bin/chatgpt-personal", "", 0o755);
        }
        home
    }

    fn at(&self, part: &str) -> String {
        at(&self.folder, part)
    }

    /// The text of the fixture for this home.
    fn real(&self, text: &str) -> String {
        let text = text.replace("<home>", self.folder.path().to_str().unwrap());
        let ids = self.new_ids.borrow();
        ids.iter().enumerate().fold(text, |text, (number, id)| text.replace(&format!("NEW{number}"), id))
    }

    /// The text of this home as the fixture has it.
    fn made(&self, text: &str) -> String {
        static NEW_ID: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\b(?:codex|claude)-([0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f-]{21})\b").unwrap());
        let mut ids = self.new_ids.borrow_mut();
        for found in NEW_ID.captures_iter(text) {
            if !ids.contains(&found[1].to_owned()) {
                ids.push(found[1].to_owned());
            }
        }
        let text = text.replace(self.folder.path().to_str().unwrap(), "<home>");
        ids.iter().enumerate().fold(text, |text, (number, id)| text.replace(id, &format!("NEW{number}")))
    }

    /// The files of the settings folder. A large one is only its size.
    fn files(&self) -> Value {
        let folder = self.at("config/asb");
        let names = asb_core::folder::read_dir_sorted(&folder).unwrap_or_default();
        let text_of = |name: String| {
            let text = self.made(&fs::read_to_string(at(&folder, &name)).unwrap());
            let shown = if text.len() > 100_000 { text.len().into() } else { text.into() };
            (name, shown)
        };
        Value::Object(names.into_iter().map(text_of).collect())
    }
}

#[cfg(unix)]
#[test]
fn the_steps_of_a_source_registry() {
    each("registries", |_, case| {
        let home = RegistryHome::new(case["personal"] == true);
        let env: Env = [("XDG_CONFIG_HOME".to_owned(), home.at("config"))].into_iter().collect();
        let options = RegistryOptions::new(home.folder.path().to_str().unwrap(), &env, Platform::Linux);
        let registry = AppSourceRegistry::new(&options).unwrap();
        home.made(&json!(registry.read().iter().map(AppSource::id).collect::<Vec<_>>()).to_string());
        let mut last = app_sources_revision(&registry.read());
        for (number, wanted) in list(&case["steps"]).iter().enumerate() {
            let step = &wanted["step"];
            // As in the generator, which has no last revision before its first step.
            let revision = match step["revision"].as_str() {
                Some("last") if number == 0 => None,
                Some("last") => Some(&*last),
                other => other,
            };
            let changed = |result: Result<String, SourceError>, registry: &AppSourceRegistry| match result {
                Ok(revision) => json!({ "ok": revision == app_sources_revision(&registry.read()) }),
                Err(error) => json!({ "error": home.made(&error.to_string()), "status": error.status_code() }),
            };
            let config = registry.config_path();
            let reply = match str(&step["kind"]) {
                "update" => {
                    let source: Lossless = js::parse_lossless(&home.real(str(&step["source"]))).unwrap();
                    changed(registry.update(&source, revision), &registry)
                }
                "remove" => changed(registry.remove(&home.real(str(&step["id"])), revision), &registry),
                "write" => {
                    write(config, home.real(str(&step["text"])));
                    // Two writes of the same size can have the same time of the clock.
                    set_file_time(config, NOW + number as i64 * 1000);
                    json!({ "ok": null })
                }
                _ => {
                    _ = fs::remove_file(config);
                    json!({ "ok": null })
                }
            };
            let of_step = |error| format!("step {number} {}: {error}", js::stringify(step));
            same_value("the reply", &reply, &wanted["reply"]).map_err(of_step)?;
            last = app_sources_revision(&registry.read());
            let provider = |id: &str, status, message: &str| ProviderEntry {
                id: id.to_owned(),
                label: String::new(),
                status,
                provider: None,
                color: None,
                message: message.to_owned(),
            };
            let row = |fields: Value| Row { fields: fields.as_object().unwrap().clone(), ..Row::default() };
            let rows = [
                json!({ "provider": "codex" }),
                json!({ "sourceId": "codex", "provider": "pi" }),
                json!({ "sourceId": "pi", "provider": "pi" }),
            ];
            let providers = [provider("codex", "ready", "Made up."), provider("pi", "warning", "")];
            let report = js::stringify_lossless(&registry.report(&providers, &rows.map(row)));
            let report = home.made(&report).replace(&format!("\"{last}\""), "true");
            same("the report", &report, str(&wanted["report"])).map_err(of_step)?;
            same("the warning", registry.warning(), str(&wanted["warning"])).map_err(of_step)?;
            same_value("the files", &home.files(), &wanted["files"]).map_err(of_step)?;
        }
        Ok(())
    });
}

struct OracleIo<'a> {
    case: &'a Value,
    calls: RefCell<Vec<String>>,
}

fn record(value: &Value) -> LiveRecord {
    let text = |name: &str| value[name].as_str().map(str::to_owned);
    LiveRecord {
        pid: value["pid"].as_u64().unwrap() as u32,
        proc_start: text("procStart").unwrap(),
        session_id: text("sessionId").unwrap(),
        host_session_id: text("hostSessionId"),
        name: match js::parse_lossless(str(&value["name"])) {
            Ok(Lossless::String(name)) => name,
            _ => panic!("{value}"),
        },
        status: None,
        waiting_for: None,
        status_updated_at: 0.0,
        cwd: None,
        kind: None,
        entrypoint: text("entrypoint"),
        started_at: 0.0,
        bridge_session_id: None,
        messaging_socket_path: text("messagingSocketPath"),
    }
}

impl OracleIo<'_> {
    fn call(&self, call: String) {
        self.calls.borrow_mut().push(call);
    }

    /// The value of the last pair with this key.
    fn pair(&self, table: &str, id: &str) -> Option<&Value> {
        list(&self.case["world"][table]).iter().rfind(|pair| pair[0] == id).map(|pair| &pair[1])
    }
}

impl TargetIo for OracleIo<'_> {
    fn platform(&self) -> Platform {
        match str(&self.case["world"]["platform"]) {
            "linux" => Platform::Linux,
            "win32" => Platform::Windows,
            _ => Platform::MacOs,
        }
    }

    fn now_ms(&self) -> f64 {
        1000.5
    }

    fn pid(&self) -> u32 {
        999
    }

    async fn registry(&self, config_dir: &str) -> Option<Registry> {
        self.call(format!("registry {config_dir}"));
        let home = list(&self.case["homes"]).iter().find(|home| home[0] == config_dir)?;
        let records = list(&home[2]).iter().map(record);
        Some(Registry { root: str(&home[1]).to_owned(), records: Arc::new(records.collect()) })
    }

    async fn claude_root(&self, source: &AppSource) -> Option<String> {
        self.call(format!("claudeRoot {}", source.id()));
        self.case["world"]["claudeRoot"].as_str().map(str::to_owned)
    }

    async fn receiver_claim(&self, source: &AppSource, app_id: &str) -> Option<sqlite::Row> {
        self.call(format!("receiverClaim {} {app_id}", source.id()));
        self.pair("claims", app_id)?.as_object().cloned().map(sqlite::Row)
    }

    async fn target_homes(&self, kind: ReferenceType, source: &AppSource) -> Vec<String> {
        self.call(format!("targetHomes {} {}", kind.name(), source.id()));
        strings(&self.case["world"]["targetHomes"])
    }

    fn owned_wake(&self, cli_session_id: &str) -> Option<u32> {
        self.pair("owned", cli_session_id).map(|pid| pid.as_u64().unwrap() as u32)
    }

    fn hold_wake(&self, cli_session_id: &str) {
        self.call(format!("holdWake {cli_session_id}"));
    }
}

fn reply<T: Serialize>(result: Result<T, Refusal>) -> String {
    js::stringify(&match result {
        Ok(found) => serde_json::to_value(found).unwrap(),
        Err(refusal) => serde_json::to_value(refusal).unwrap(),
    })
}

#[test]
fn the_session_of_a_reference_and_its_live_process() {
    let caller = Caller { config_dir: "/homes/one", runtime_session_id: "00000000-0000-4000-8000-000000000900" };
    each("references", |_, case| {
        let sources: Vec<AppSource> = list(&case["sources"]).iter().map(AppSource::from_fields).collect();
        let tags: HashMap<String, String> = serde_json::from_value(case["tags"].clone()).unwrap();
        let machine = Machine {
            machine_id: str(&case["machine"]["machineId"]).to_owned(),
            name: str(&case["machine"]["machineName"]).to_owned(),
        };
        let members = list(&case["members"]).iter().map(|member| GroupMember {
            machine_id: str(&member["machineId"]).to_owned(),
            name: str(&member["name"]).to_owned(),
            is_online: member["online"] == true,
            is_self: member["isSelf"] == true,
        });
        let members: Vec<_> = members.collect();
        let threads = list(&case["threads"]).iter().map(|thread| {
            let mut row = Row { fields: thread["row"].as_object().unwrap().clone(), ..Row::default() };
            row.hidden.cli_session_ids = thread["cliIds"].as_array().map(|_| strings(&thread["cliIds"]));
            row
        });
        let threads: Vec<Row> = threads.collect();
        let context = ReferenceContext {
            threads: &threads,
            sources: &sources,
            tags: &tags,
            machine: &machine,
            members: &members,
        };
        let io = OracleIo { case, calls: RefCell::default() };
        let same_reply = |place: &str, text: String, wanted: &Value| {
            same(place, &text, str(&wanted["reply"]))?;
            same_value(format!("the calls of {place}"), &json!(io.calls.take()), &wanted["calls"])
        };
        for check in list(&case["checks"]) {
            let reference = str(&check["reference"]);
            let skills =
                CallerSkills { pipe_proof: check["pipeProof"] == true, host_check: check["hostCheck"] == true };
            let send = Send { message_id: Some("m1"), remaining_ms: check["remainingMs"].as_f64().unwrap() };
            let of_check = |error| format!("{reference}: {error}");
            let resolved = resolve_session_reference(reference, check["sourceId"].as_str(), &context);
            same("resolve", &reply(resolved), str(&check["resolve"])).map_err(of_check)?;
            let bound = run(bind_local_target(reference, caller, skills, send, &context, &io));
            same_reply("local", reply(bound), &check["local"]).map_err(of_check)?;
            let member = run(member_target(reference, caller, &context, &io));
            let text = member.map_or_else(
                |refusal| reply::<()>(Err(refusal)),
                |target| {
                    let mut back = json!({ "runtimeSessionId": target.return_to.runtime_session_id, "pid": target.return_to.pid,
                        "procStart": target.return_to.proc_start });
                    if let Some(socket) = target.return_to.messaging_socket_path {
                        back["messagingSocketPath"] = socket.into();
                    }
                    back["configDir"] = target.return_to.config_dir.into();
                    let identity = js::stringify(&serde_json::to_value(target.identity).unwrap());
                    let name = js::stringify_lossless(&target.name.into());
                    format!("{{\"ok\":true,\"identity\":{identity},\"name\":{name},\"returnTo\":{}}}", js::stringify(&back))
                },
            );
            same_reply("member", text, &check["member"]).map_err(of_check)?;
            if !check["fromMember"].is_null() {
                let bound = run(bind_member_target(reference, send, &context, &io));
                same_reply("from a member", reply(bound), &check["fromMember"]).map_err(of_check)?;
            }
        }
        let listed = list(&case["listed"]).iter().map(|peer| ListedPeer {
            machine_id: str(&peer["machineId"]).to_owned(),
            session_id: str(&peer["sessionId"]).to_owned(),
        });
        let listed: Vec<_> = listed.collect();
        let skills = &case["skills"];
        let is_compact = skills["compact"] == true;
        let skills = CallerSkills { pipe_proof: skills["pipeProof"] == true, host_check: skills["hostCheck"] == true };
        let references = run(references_for_list(caller, skills, is_compact, &context, &io, &listed));
        same_reply("the list", reply(references), &case["list"])
    });
}

#[cfg(unix)]
#[test]
fn the_loads_of_made_up_stores_of_all_apps() {
    use std::os::unix::fs::PermissionsExt;
    each("loads", |_, case| {
        let folder = TempDir::new().unwrap();
        let home = folder.path().to_str().unwrap();
        let real = |value: &Value| str(value).replace("<home>", home);
        for database in list(&case["databases"]) {
            let file = real(&database[0]);
            fs::create_dir_all(dirname(&file)).unwrap();
            Connection::open(file).unwrap().execute_batch(&real(&database[1])).unwrap();
        }
        for file in list(&case["files"]) {
            let path = real(&file[0]);
            write(&path, real(&file[1]));
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            set_file_time(&path, NOW + file[2].as_i64().unwrap());
        }
        let sources: Value = js::parse(&js::stringify(&case["sources"]).replace("<home>", home)).unwrap();
        let sources: Vec<AppSource> = list(&sources).iter().map(AppSource::from_fields).collect();
        let claude = ClaudeSources::default();
        claude.local.use_question_text(true);
        let readers = Readers::system(Arc::new(CodexReader::default()), &claude, home, &Env::new());
        let programs = (case["programs"] == true).then(both_programs);
        let scheme = case["rune"].as_str().map(|_| "opencode");
        let tools = LoadTools {
            find_rune: Arc::new(move || scheme),
            find_programs: Arc::new(move || Ok(programs.clone())),
            ..no_tools(home)
        };
        let loader = Loader::new(readers, tools);
        let machine = Machine { machine_id: MACHINE.to_owned(), name: "desk".to_owned() };
        let waits = |app: &str| -> HashMap<String, f64> {
            list(&case["waits"][app]).iter().map(|wait| (str(&wait[0]).to_owned(), wait[1].as_f64().unwrap())).collect()
        };
        for (number, scan) in list(&case["scans"]).iter().enumerate() {
            let input = LoadInput {
                sources: &sources,
                machine: &machine,
                codex_watch: None,
                other_watch: None,
                now_ms: NOW + scan["offset"].as_i64().unwrap(),
            };
            let board = run(loader.load(input, || OpenApprovals { codex: waits("codex"), agy: waits("agy") })).unwrap();
            same_board(&board, scan, home).map_err(|error| format!("scan {number}: {error}"))?;
        }
        Ok(())
    });
}

/// Two Claude profiles whose scans run at the same time and share what they looked at: the hints of the source check are the ones of the baseline.
#[cfg(unix)]
#[test]
fn the_trusted_scans_and_source_checks_of_two_claude_profiles() {
    use asb_core::reader::FileChange;
    each("trusted", |_, case| {
        let folder = TempDir::new().unwrap();
        let home = folder.path().to_str().unwrap();
        let real = |value: &Value| str(value).replace("<home>", home);
        let put = |file: &Value, text: &Value, offset: &Value| {
            append(&real(file), str(text));
            set_file_time(&real(file), NOW + offset.as_i64().unwrap());
        };
        for file in list(&case["files"]) {
            put(&file[0], &file[1], &file[2]);
        }
        let sources: Value = js::parse(&js::stringify(&case["sources"]).replace("<home>", home)).unwrap();
        let sources: Vec<AppSource> = list(&sources).iter().map(AppSource::from_fields).collect();
        let claude = ClaudeSources::default();
        claude.local.use_question_text(true);
        let readers = Readers::system(Arc::new(CodexReader::default()), &claude, home, &Env::new());
        let loader = Loader::new(readers, no_tools(home));
        let machine = Machine { machine_id: MACHINE.to_owned(), name: "desk".to_owned() };
        let folders = ["app-one", "app-two", "one/projects", "two/projects", "one/sessions", "two/sessions"];
        let folders = folders.map(|name| at(home, name)).to_vec();
        let mut hints: Vec<FileChange> = Vec::new();
        let first = json!({ "offset": 0, "changes": [] });
        let steps = [&first].into_iter().chain(list(&case["steps"]));
        for (number, (step, wanted)) in steps.zip(list(&case["scans"])).enumerate() {
            let mut changes: Vec<FileChange> = Vec::new();
            let mut report = |file_path: String, index: bool| match changes
                .iter_mut()
                .find(|change| change.file_path == file_path)
            {
                Some(change) => change.index |= index,
                None => changes.push(FileChange { file_path, index }),
            };
            for change in list(&step["changes"]) {
                put(&change["file"], &change["text"], &step["offset"]);
                if change["isReported"] == true {
                    report(real(&change["file"]), change["index"] == true);
                }
            }
            if step["usesHints"] == true {
                hints.drain(..).for_each(|change| report(change.file_path, change.index));
            }
            changes.iter().for_each(|change| loader.readers.invalidate("claude", change));
            let watch = WatchState {
                changes,
                directories: folders.clone(),
                recursive: folders.clone(),
                ..WatchState::default()
            };
            let input = LoadInput {
                sources: &sources,
                machine: &machine,
                codex_watch: None,
                other_watch: (number > 0).then_some(watch),
                now_ms: NOW + step["offset"].as_i64().unwrap(),
            };
            let board = run(loader.load(input, OpenApprovals::default)).unwrap();
            let of_scan = |error| format!("scan {number}: {error}");
            same_board(&board, wanted, home).map_err(of_scan)?;
            hints = board.hidden.source_check.as_ref().unwrap().run().into_iter().map(|hint| hint.change).collect();
            let text =
                |change: &FileChange| format!("claude {} {}", change.file_path.replace(home, "<home>"), change.index);
            let mut texts: Vec<String> = hints.iter().map(text).collect();
            texts.sort();
            // `null`: in the baseline they depend on the speed of the reads.
            if !wanted["hints"].is_null() {
                same_value("the hints", &json!(texts), &wanted["hints"]).map_err(of_scan)?;
            }
        }
        Ok(())
    });
}

#[cfg(unix)]
#[test]
fn the_watched_folders_and_their_events() {
    let names = strings(&VALUES["eventNames"]);
    let (env, remote) = (Env::new(), Arc::new(RemoteReader::default()));
    each("watches", |_, case| {
        let sources: Vec<AppSource> = list(&case["sources"]).iter().map(AppSource::from_fields).collect();
        let options = WatchOptions {
            config_path: str(&case["configPath"]),
            home: "<home>",
            env: &env,
            platform: Platform::Linux,
            remote: &remote,
        };
        let specs = source_watch_paths(&sources, &options).into_iter().map(|spec| {
            let accepts = |name: &String| {
                [false, true].map(|is_rename| u8::from(spec.accepts(name, is_rename)).to_string()).concat()
            };
            json!({ "path": spec.path, "source": spec.source, "recursive": spec.recursive, "optional": spec.optional,
                "accepts": names.iter().map(accepts).collect::<Vec<_>>().join(" ") })
        });
        let specs: Vec<Value> = specs.collect();
        assert_eq!(specs.len(), list(&case["specs"]).len());
        specs.iter().zip(list(&case["specs"])).try_for_each(|(got, wanted)| same_value(&wanted["path"], got, wanted))
    });
}
