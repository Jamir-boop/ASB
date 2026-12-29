//! The rows of made-up session stores of all apps, through the loader with the readers of the engine: the row parts of `app-sources`, `codex-data`,
//! `codex-asb-reader`, `model-effort`, `opencode-data`, `pi-data`, `mcode-data`, `antigravity-data`, `claude-cli-data`, `claude-remote-data`,
//! `question-text`, `asb-windows`, and `phone-approvals`. Unix only: some stores need a file mode or a live process.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;

use asb_core::js::Lossless;
use asb_core::opencode::rows::{default_open_code_state_dir, open_code_bridge_id};
use asb_core::process::process_start;
use asb_core::references::is_uuid;
use asb_core::sources::{AppSourceRegistry, RegistryOptions};
use asb_engine::sources::SourceRegistry;
use flate2::Compression;
use flate2::write::GzEncoder;
use rusqlite::Connection;

use super::*;

pub(super) const MINUTE: i64 = 60_000;
pub(super) const DAY: i64 = 24 * HOUR;
const UNREADABLE_LOGS: &str = "ASB cannot read the Codex session logs, so Codex cards show Unknown.";

pub(super) fn uuid(number: usize) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

/// A home with the readers of the engine.
pub(super) struct Stores {
    folder: TempDir,
    pub(super) loader: Loader,
    pub(super) sources: Vec<AppSource>,
    claude: ClaudeSources,
    changes: Cell<i64>,
}

impl Stores {
    pub(super) fn new(sources: &[(&str, &str)]) -> Self {
        let folder = TempDir::new().unwrap();
        let home = folder.path().to_str().unwrap().to_owned();
        let claude = ClaudeSources::default();
        let readers = Readers::system(Arc::new(CodexReader::default()), &claude, &home, &Env::new());
        let sources = sources.iter().map(|(provider, folder)| source(provider, &at(&home, folder))).collect();
        Self { loader: Loader::new(readers, no_tools(&home)), folder, sources, claude, changes: Cell::default() }
    }

    pub(super) fn home(&self) -> &str {
        self.folder.path().to_str().unwrap()
    }

    pub(super) fn at(&self, part: &str) -> String {
        at(&self.folder, part)
    }

    pub(super) fn sql(&self, part: &str, sql: &str) {
        let file = self.at(part);
        fs::create_dir_all(dirname(&file)).unwrap();
        Connection::open(&file).unwrap().execute_batch(sql).unwrap();
        self.stamp(&file);
    }

    /// Two changes of a database that keep its size can have the same time of the clock, and a reader then keeps its last result.
    fn stamp(&self, file: &str) {
        self.changes.set(self.changes.get() + 1);
        set_file_time(file, NOW + self.changes.get());
    }

    /// A private file of ASB with this time.
    pub(super) fn write(&self, part: &str, text: impl AsRef<[u8]>, at_ms: i64) {
        let file = self.at(part);
        write(&file, text);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        set_file_time(&file, at_ms);
    }

    pub(super) fn scan(&self, now_ms: i64) -> Board {
        run(load(&self.loader, &self.sources, now_ms))
    }

    fn registry(&self) -> AppSourceRegistry {
        let options = RegistryOptions::new(self.home(), &Env::new(), Platform::Linux);
        AppSourceRegistry::new(&RegistryOptions { discover_personal: false, ..options }).unwrap()
    }

    /// A new profile with a launcher.
    fn profile(&self, provider: &str, folder: &str, extra: Value) -> Lossless {
        let launcher = self.at("bin/chatgpt");
        if !Path::new(&launcher).exists() {
            write(&launcher, "#!/bin/sh\n");
            fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::create_dir_all(self.at(folder)).unwrap();
        let fields = json!({ "provider": provider, "label": format!("App {folder}"), "dataDir": self.at(folder), "launcher": launcher, "enabled": true });
        with(&fields, extra).into()
    }

    /// The registry record of the process of this test, as Claude Code writes it.
    pub(super) fn live_record(&self, folder: &str, extra: Value) {
        let pid = std::process::id();
        let record = json!({ "pid": pid, "procStart": process_start(pid).unwrap(), "name": "", "cwd": "/work/live", "entrypoint": "cli",
            "kind": "interactive", "startedAt": NOW - 120_000, "status": "idle" });
        write(&self.at(&format!("{folder}/{pid}.json")), with(&record, extra).to_string());
    }
}

/// The values of these fields by the external ID of each row.
pub(super) fn by_external_id(board: &Board, names: &[&str]) -> HashMap<String, Value> {
    board.threads.iter().map(|row| (row.text(key::EXTERNAL_ID).to_owned(), fields(row, names))).collect()
}

pub(super) fn codex_event(at_ms: i64, payload: Value) -> Value {
    json!({ "type": "event_msg", "timestamp": iso(at_ms), "payload": payload })
}

pub(crate) const CODEX_TABLE: &str = "create table threads (id text primary key, rollout_path text, title text, source text, created_at_ms integer, \
    updated_at_ms integer, archived integer, model text, reasoning_effort text, name text, creator_account_id text, creator_user_id text);";

pub(crate) fn codex_row(id: &str, rollout: &str, title: &str, source: &str, updated_at_ms: i64) -> String {
    let created = updated_at_ms - HOUR;
    format!(
        "insert into threads (id, rollout_path, title, source, created_at_ms, updated_at_ms, archived) \
         values ('{id}', '{rollout}', '{title}', '{source}', {created}, {updated_at_ms}, 0);"
    )
}

// app-sources

#[test]
fn separate_stores_scope_their_lineage_and_keep_the_ids_and_links_of_the_app() {
    let home = Stores::new(&[]);
    fs::create_dir(home.at(".codex")).unwrap();
    let registry = home.registry();
    registry.update(&home.profile("codex", "second", json!({})), None).unwrap();
    let sources = registry.read();
    let extra = sources.iter().find(|source| !source.is_builtin()).unwrap();
    let second = home.at("second");
    let reader = FakeReader::new(move |source, _| {
        let is_second = source.data_dir == second;
        Ok(loaded(threads_of(&json!([
            { "id": ID, "provider": "codex", "lifecycleRunning": false, "latestLifecycleAtMs": NOW - 10_000, "nativeUnread": true,
              "title": if is_second { "Second root" } else { "Default root" } },
            { "id": uuid(1), "provider": "codex", "isSubagent": true, "parentThreadId": ID, "lifecycleRunning": is_second,
              "agentStartedAtMs": NOW - 5_000, "agentActivityAtMs": NOW, "latestLifecycleAtMs": NOW - 5_000,
              "latestLifecycleKind": if is_second { "task_started" } else { "task_complete" } },
        ]))))
    });
    let loader = Loader::new(Readers { codex: reader, ..no_readers() }, no_tools(home.home()));
    let board = run(load(&loader, &sources, NOW));
    let (main, other) = (find(&board, ID), find(&board, &format!("{}:{ID}", extra.id())));
    let names = [
        "state",
        "subagentCount",
        "workingSinceMs",
        "externalId",
        "canOpen",
        "sourceLabel",
        "sourceShowMarker",
        "sourceNumber",
        "sourceCount",
    ];
    assert_eq!(fields(main, &names), json!(["idle", 1, 0, ID, true, "Codex", true, 1, 2]));
    assert_eq!(fields(other, &names), json!(["working", 1, NOW - 5_000, ID, true, "App second", true, 2, 2]));
    assert_eq!(other.text(key::APP_DEEP_LINK), format!("codex://threads/{ID}"));
    let main_source = sources.iter().find(|source| source.id() == "codex").unwrap();
    assert_eq!([main, other].map(|row| row.text(key::SOURCE_COLOR)), [main_source.color(), extra.color()]);
    let json = js::stringify(&Value::Object(other.fields.clone()));
    assert!(!json.contains("launcher") && !json.contains(&home.at("second")), "{json}");
    assert_eq!(other.hidden.source_dir.as_deref(), Some(&*home.at("second")));
}

#[test]
fn enabled_sources_load_independently_and_claude_uses_its_registered_profile_and_transcript_root() {
    let home = Stores::new(&[]);
    let registry = home.registry();
    registry.update(&home.profile("codex", "failed", json!({})), None).unwrap();
    let mcode = registry.read().into_iter().find(|source| source.id() == "mcode").unwrap();
    let mut mcode = mcode.to_json().to_value();
    mcode.as_object_mut().unwrap().shift_remove("builtin");
    registry.update(&with(&mcode, json!({ "enabled": false })).into(), None).unwrap();
    let projects = home.at("claude-projects");
    let claude = home.profile("claude-desktop-code", "claude-extra", json!({ "projectsDir": projects }));
    registry.update(&claude, None).unwrap();
    let sources = registry.read();
    let claude_dir = home.at("claude-extra");
    let claude = FakeReader::new(move |source, _| {
        if source.data_dir != claude_dir {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
        }
        assert_eq!(source.projects_dir, projects);
        Ok(loaded(threads_of(&json!([{ "id": format!("claude-desktop-code:{LOCAL_ID}"), "externalId": LOCAL_ID,
            "provider": "claude-desktop-code", "lifecycleRunning": false }]))))
    });
    let failed = home.at("failed");
    let codex = FakeReader::new(move |source, _| {
        let missing = LoadError::from(std::io::Error::from(std::io::ErrorKind::NotFound));
        Err(if source.data_dir == failed { LoadError::new("Bad sqlite") } else { missing })
    });
    let loader = Loader::new(Readers { codex, claude, ..no_readers() }, no_tools(home.home()));
    let mut board = run(load(&loader, &sources, NOW));
    assert_eq!(board.threads.len(), 1);
    let row = &board.threads[0];
    let (source_id, id) = row.text(key::ID).split_once(':').unwrap();
    assert!(source_id.strip_prefix("claude-").is_some_and(is_uuid), "{source_id}");
    assert_eq!(id, format!("claude-desktop-code:{LOCAL_ID}"));
    assert_eq!(row.text(key::APP_DEEP_LINK), format!("claude://code/continue?session={LOCAL_ID}"));
    assert_eq!(row.text(key::SOURCE_COLOR), sources.last().unwrap().color());
    assert_eq!(fields(row, &["sourceNumber", "sourceCount"]), json!([2, 2]));
    let report = |board: &Board| registry.report(&board.providers, &board.threads).to_value()["sources"].clone();
    let column = |name: &str| -> Vec<Value> {
        report(&board).as_array().unwrap().iter().map(|source| source[name].clone()).collect()
    };
    let wanted = ["missing", "missing", "missing", "missing", "missing", "disabled", "error", "ready"];
    assert_eq!(column("status"), wanted);
    assert_eq!(column("sessionCount").last(), Some(&json!(1)));
    assert_eq!(column("sourceNumber"), [1, 1, 1, 1, 1, 1, 2, 2]);
    assert_eq!(column("sourceCount"), [2, 2, 1, 1, 1, 1, 2, 2]);
    board.providers.last_mut().unwrap().status = "warning";
    assert_eq!(report(&board).as_array().unwrap().last().unwrap()["status"], "warning");
}

#[test]
fn registered_codex_stores_select_their_own_database_names_and_lifecycle_without_source_writes() {
    let home = Stores::new(&[]);
    let mut files = Vec::new();
    for (root, database, name, kind) in [
        (".codex", "state_5.sqlite", "Default name", "task_complete"),
        ("second", "state_7.sqlite", "Personal name", "task_started"),
    ] {
        let rollout = home.at(&format!("{root}/sessions/rollout-{ID}.jsonl"));
        let sql = format!("{CODEX_TABLE}{}", codex_row(ID, &rollout, "Database title", "cli", NOW));
        home.sql(&format!("{root}/{database}"), &sql);
        write(&rollout, jsonl(&[codex_event(NOW - 1000, json!({ "type": kind }))]));
        let entries = [
            ("session_index.jsonl", jsonl(&[json!({ "id": ID, "thread_name": name })])),
            (".codex-global-state.json", "{}".to_owned()),
            ("auth.json", "Do not read private credentials".to_owned()),
        ];
        for (name, text) in entries {
            write(&home.at(&format!("{root}/{name}")), text);
        }
        files.extend(
            [database, "session_index.jsonl", ".codex-global-state.json", "auth.json"]
                .map(|name| home.at(&format!("{root}/{name}"))),
        );
        files.push(rollout);
    }
    let read = || files.iter().map(|file| fs::read(file).unwrap()).collect::<Vec<_>>();
    let before = read();
    let registry = home.registry();
    registry.update(&home.profile("codex", "second", json!({})), None).unwrap();
    let board = run(load(&home.loader, &registry.read(), NOW));
    assert_eq!(board.threads.len(), 2);
    let names = ["title", "state", "sourceName"];
    let main = find(&board, ID);
    let other = board.threads.iter().find(|row| row.text(key::ID) != ID).unwrap();
    assert_eq!(fields(main, &names), json!(["Default name", "idle", "codex"]));
    assert_eq!(fields(other, &names), json!(["Personal name", "working", "app-second"]));
    assert!(!board.to_json().contains("private credentials"));
    assert_eq!(read(), before);
}

#[test]
fn an_extra_profile_without_a_launcher_keeps_its_rows_but_cannot_open_them() {
    let home = Stores::new(&[]);
    let registry = home.registry();
    registry.update(&home.profile("codex", "second", json!({})), None).unwrap();
    let mut stored = js::parse(&fs::read_to_string(registry.config_path()).unwrap()).unwrap();
    stored["sources"].as_array_mut().unwrap().last_mut().unwrap()["launcher"] = "".into();
    write(registry.config_path(), stored.to_string());
    let codex = FakeReader::of(&json!([{ "id": ID, "provider": "codex" }]));
    let loader = Loader::new(Readers { codex, ..no_readers() }, no_tools(home.home()));
    let board = run(load(&loader, &registry.read(), NOW));
    let row = board.threads.iter().find(|row| row.text(key::ID) != ID).unwrap();
    assert_eq!(fields(row, &["canOpen", "appDeepLink"]), json!([false, format!("codex://threads/{ID}")]));
    let entry = board.providers.last().unwrap();
    assert_eq!((entry.status, &*entry.message), ("error", "Select an installed app launcher for App second."));
    let report = registry.report(&board.providers, &board.threads).to_value();
    assert_eq!(report["sources"].as_array().unwrap().last().unwrap()["status"], "error");
}

/// The saves of the async registry run in the order of their calls, also when nobody waits for them and when one fails.
#[test]
fn the_saves_of_the_engine_run_in_the_order_of_their_calls() {
    let home = Stores::new(&[]);
    let registry = SourceRegistry::new(Arc::new(home.registry()));
    let profiles: Vec<_> = (0..5).map(|index| home.profile("codex", &format!("p{index}"), json!({}))).collect();
    run(async {
        let mut saves: Vec<_> = profiles.into_iter().map(|profile| registry.update(profile, None)).collect();
        let bad = registry.update(Lossless::from(json!({ "provider": "codex" })), None);
        let last = home.profile("codex", "last", json!({}));
        let last = registry.update(last, None);
        // A caller that goes away does not stop its save.
        drop(saves.remove(3));
        assert_eq!(bad.await.unwrap_err().status_code(), Some(400));
        last.await.unwrap();
        for save in saves {
            save.await.unwrap();
        }
        let labels: Vec<String> = registry.read().await.unwrap()[6..].iter().map(AppSource::label).collect();
        assert_eq!(labels, ["App p0", "App p1", "App p2", "App p3", "App p4", "App last"]);
        let stale = registry.remove("codex".to_owned(), Some("old".to_owned())).await;
        assert_eq!(stale.unwrap_err().status_code(), Some(409));
    });
}

// Codex

#[test]
fn opening_a_codex_thread_keeps_the_time_and_the_place_of_its_row_until_a_new_turn() {
    let home = Stores::new(&[("codex", "codex")]);
    let ago = |minutes: f64| NOW - (minutes * 60_000.0) as i64;
    let turn = |start: f64, end: f64| {
        let answer = json!({ "type": "agent_message", "message": "Done.", "phase": "final_answer" });
        [
            codex_event(ago(start), json!({ "type": "task_started" })),
            codex_event(ago(end + 0.1), answer),
            codex_event(ago(end), json!({ "type": "task_complete" })),
        ]
    };
    let settings = codex_event(
        ago(1.0),
        json!({ "type": "thread_settings_applied", "thread_id": "synthetic", "thread_settings": {} }),
    );
    let rollout = |name: &str| home.at(&format!("codex/rollout-{name}.jsonl"));
    append(&rollout("opened"), jsonl(&turn(110.0, 100.0)));
    append(&rollout("other"), jsonl(&turn(60.0, 50.0)));
    append(&rollout("bare"), jsonl(std::slice::from_ref(&settings)));
    let rows = [("opened", 100.0), ("other", 50.0), ("bare", 1.0), ("missing", 7.0)]
        .map(|(id, minutes)| codex_row(id, &rollout(id), id, "vscode", ago(minutes)));
    home.sql("codex/state_5.sqlite", &format!("{CODEX_TABLE}{}", rows.concat()));
    let order = || {
        let board = home.scan(NOW);
        board
            .threads
            .iter()
            .map(|row| (row.text(key::ID).to_owned(), NOW - row.ms(key::UPDATED_AT_MS) as i64))
            .collect::<Vec<_>>()
    };
    let row = |id: &str, minutes: f64| (id.to_owned(), NOW - ago(minutes));
    // A rollout with no turn entry and a missing rollout keep the database time.
    let first = [row("bare", 1.0), row("missing", 7.0), row("other", 50.0), row("opened", 100.0)];
    assert_eq!(order(), first);
    // The app opens the old thread: it writes a settings entry, and Codex moves the database time.
    let touch = |minutes: f64| {
        home.sql(
            "codex/state_5.sqlite",
            &format!("update threads set updated_at_ms = {} where id = 'opened'", ago(minutes)),
        )
    };
    append(&rollout("opened"), jsonl(&[settings]));
    touch(1.0);
    assert_eq!(order(), first);
    append(&rollout("opened"), jsonl(&turn(0.5, 0.2)));
    touch(0.2);
    assert_eq!(order(), [row("opened", 0.2), row("bare", 1.0), row("missing", 7.0), row("other", 50.0)]);
}

#[test]
fn codex_rows_have_the_desktop_name_the_model_the_unread_mark_and_a_cut_title() {
    let home = Stores::new(&[("codex", "codex")]);
    let long = "😀".repeat(5000);
    let cases = [
        (
            "https://example.test/report?view=1\n\nReview the report.",
            "",
            "",
            "https://example.test/report?view=1\n\nReview the report.",
        ),
        ("", "", "", "Untitled session"),
        ("Stored title", "  Desktop name\nwith spacing  ", "Sidebar title", "  Desktop name\nwith spacing  "),
        ("Stored fallback", "", "  Raw name  ", "  Raw name  "),
        (&*long, "", "", &*format!("{}…", "😀".repeat(299))),
    ];
    let quoted = |text: &str| if text.is_empty() { "null".to_owned() } else { format!("'{text}'") };
    let mut sql = CODEX_TABLE.to_owned();
    for (index, (title, name, _, _)) in cases.iter().enumerate() {
        sql += &format!(
            "insert into threads values ('{}', null, {}, 'vscode', 1, {NOW}, 0, 'gpt-5.5-codex', 'medium', {}, 'account', 'user');",
            uuid(index),
            quoted(title),
            quoted(name)
        );
    }
    home.sql("codex/state_5.sqlite", &sql);
    let entries: Vec<Value> = cases
        .iter()
        .enumerate()
        .filter(|(_, case)| !case.2.is_empty())
        .map(|(index, case)| json!({ "id": uuid(index), "thread_name": case.2 }))
        .collect();
    write(&home.at("codex/session_index.jsonl"), jsonl(&entries));
    let state = home.at("codex/.codex-global-state.json");
    let unread = json!({ "electron-thread-read-state-v1": { "version": 1,
        "unreadByIdentity": { "[\"account\",\"user\"]": { "local:": [uuid(0)] } } } });
    write(&state, unread.to_string());
    let board = home.scan(NOW);
    for (index, case) in cases.iter().enumerate() {
        let row = find(&board, &uuid(index));
        assert_eq!(fields(row, &["title", "model", "effort"]), json!([case.3, "gpt-5.5-codex", "medium"]));
    }
}

#[test]
fn the_codex_source_warns_only_when_no_unarchived_root_can_read_its_session_log() {
    let child = json!({ "subagent": { "thread_spawn": { "parent_thread_id": uuid(0) } } }).to_string();
    let check = |rows: &[(&str, bool, bool)]| {
        let home = Stores::new(&[("codex", "codex")]);
        let log = |name: &str| home.at(&format!("codex/rollout-{name}.jsonl"));
        // A log with a turn, a log with no event that ASB reads, and an empty log. `gone` has no file.
        write(&log("turn"), jsonl(&[codex_event(NOW, json!({ "type": "task_complete" }))]));
        write(&log("quiet"), jsonl(&[json!({ "payload": { "type": "token_count" } })]));
        write(&log("empty"), "");
        let mut sql = CODEX_TABLE.to_owned();
        for (index, (name, is_archived, is_child)) in rows.iter().enumerate() {
            sql += &codex_row(&uuid(index), &log(name), "", if *is_child { &child } else { "vscode" }, NOW);
            sql += &format!("update threads set archived = {} where id = '{}';", u8::from(*is_archived), uuid(index));
        }
        home.sql("codex/state_5.sqlite", &sql);
        let board = home.scan(NOW);
        let states: Vec<String> = board.threads.iter().map(|row| row.text(key::STATE).to_owned()).collect();
        (board.providers[0].status, board.providers[0].message.clone(), states)
    };
    let status = |rows: &[(&str, bool, bool)]| check(rows).0;
    let log = |name: &'static str| (name, false, false);
    assert_eq!(check(&[log("gone")]), ("warning", UNREADABLE_LOGS.to_owned(), vec!["unknown".to_owned()]));
    assert_eq!(status(&[log("gone"), log("gone")]), "warning");
    // A readable log, with or without an event, shows that the reader works. A broken log then shows only its own card.
    for other in ["turn", "quiet", "empty"] {
        assert_eq!(check(&[log("gone"), log(other)]).0, "ready", "{other}");
    }
    // No unarchived root: no rows, an archived row, or a child with no log.
    assert_eq!(status(&[]), "ready");
    assert_eq!(status(&[("gone", true, false)]), "ready");
    assert_eq!(status(&[log("turn"), ("gone", false, true)]), "ready");
    assert_eq!(status(&[log("gone"), ("turn", false, true)]), "warning");
}

/// "the Codex phone hold gives the same row and input sound as a bridge approval wait", without the sound.
#[test]
fn an_approval_that_only_the_engine_knows_gives_the_row_of_a_bridge_approval_wait() {
    let home = TempDir::new().unwrap();
    let home = home.path().to_str().unwrap();
    let thread = json!({ "id": "row", "externalId": "key", "provider": "codex", "source": "cli", "lifecycleRunning": true, "updatedAtMs": NOW - 10_000,
        "latestLifecycleAtMs": NOW - 10_000, "agentStartedAtMs": NOW - 10_000 });
    let child = json!({ "id": "child", "externalId": "child-key", "provider": "codex", "isSubagent": true, "parentThreadId": "row", "lifecycleRunning": false });
    let scan = |thread: &Value, approvals: OpenApprovals| {
        let readers = Readers { codex: FakeReader::of(&json!([thread, child])), ..no_readers() };
        let (loader, machine) = (Loader::new(readers, no_tools(home)), no_machine());
        let sources = [source("codex", home)];
        let input =
            LoadInput { sources: &sources, machine: &machine, codex_watch: None, other_watch: None, now_ms: NOW };
        run(loader.load(input, move || approvals)).unwrap().threads.remove(0)
    };
    let codex =
        |id: &str| OpenApprovals { codex: HashMap::from([(id.to_owned(), NOW as f64)]), ..OpenApprovals::default() };
    let plain = scan(&thread, OpenApprovals::default());
    assert_eq!(plain.text(key::STATE), "working");
    let held = scan(&thread, codex("key"));
    let wait = json!({ "awaitingPermission": true, "questionNonBlocking": false, "pendingToolAtMs": NOW });
    assert_eq!(held, scan(&with(&thread, wait), OpenApprovals::default()));
    assert_eq!(fields(&held, &["state", "actionRequired"]), json!(["waiting", true]));
    assert_eq!(held.hidden.action_at_ms, NOW as f64);
    // A subagent has no row, so its approval waits for nobody; an agy approval is not one of a Codex session.
    assert_eq!(scan(&thread, codex("child-key")), plain);
    let agy = OpenApprovals { agy: codex("key").codex, ..OpenApprovals::default() };
    assert_eq!(scan(&thread, agy), plain);
}

// OpenCode

pub const OPENCODE_TABLES: &str = "create table session_v2 (id text, project_id text, parent_id text, slug text, directory text, title text, \
    time_created integer, time_updated integer, time_archived integer, time_suspended integer, time_idle integer, time_viewed integer, \
    idle_outcome text, model text); create table session_message (id text, session_id text, type text, seq integer, time_created integer, \
    time_updated integer, data text);";

pub fn open_code_row(id: &str, extra: Value) -> String {
    let row = json!({ "id": id, "directory": "/work/app", "title": id, "time_created": NOW - 2 * HOUR, "time_updated": NOW - 2 * HOUR });
    let Value::Object(row) = with(&row, extra) else { unreachable!() };
    let values: Vec<String> = row.values().map(|value| value.to_string().replace('"', "'")).collect();
    let names: Vec<&str> = row.keys().map(String::as_str).collect();
    format!("insert into session_v2 ({}) values ({});", names.join(", "), values.join(", "))
}

fn open_code_message(id: &str, kind: &str, at_ms: i64, data: &str) -> String {
    format!("insert into session_message values ('m', '{id}', '{kind}', 1, {at_ms}, {at_ms}, '{data}');")
}

#[test]
fn opencode_roots_map_to_rows_with_states_outcomes_unread_archive_and_subagents() {
    let home = Stores::new(&[("opencode", "opencode")]);
    let sql = [
        open_code_row(
            "ses_working",
            json!({ "time_suspended": NOW - 10 * MINUTE, "time_idle": NOW - HOUR, "idle_outcome": "succeeded",
            "time_viewed": NOW - HOUR, "model": "anthropic/claude-sonnet-5-5" }),
        ),
        open_code_message("ses_working", "assistant", NOW - 2 * MINUTE, "{}"),
        open_code_row("ses_child", json!({ "parent_id": "ses_working" })),
        open_code_message("ses_child", "assistant", NOW - MINUTE, "{}"),
        open_code_row("ses_stale", json!({ "time_suspended": NOW - 9 * HOUR })),
        open_code_message("ses_stale", "assistant", NOW - 8 * HOUR, "{}"),
        open_code_row("ses_done", json!({ "time_idle": NOW - 5 * MINUTE, "idle_outcome": "succeeded" })),
        open_code_row(
            "ses_failed",
            json!({ "time_idle": NOW - 6 * MINUTE, "idle_outcome": "failed", "time_viewed": NOW - MINUTE }),
        ),
        open_code_row(
            "ses_stopped",
            json!({ "time_idle": NOW - 7 * MINUTE, "idle_outcome": "interrupted", "time_viewed": NOW - 8 * MINUTE }),
        ),
        open_code_row("ses_new", json!({ "title": "", "slug": "quiet-moth" })),
        open_code_row(
            "ses_archived",
            json!({ "time_idle": NOW - 3 * HOUR, "idle_outcome": "succeeded", "time_viewed": NOW - 2 * HOUR,
            "time_archived": NOW - HOUR }),
        ),
        open_code_row("ses_quota", json!({ "time_idle": NOW - 5 * MINUTE, "idle_outcome": "failed" })),
        open_code_message("ses_quota", "assistant", NOW - 6 * MINUTE, r#"{"error":{"type":"provider.quota"}}"#),
    ];
    home.sql("opencode/opencode.db", &format!("{OPENCODE_TABLES}{}", sql.concat()));
    let board = home.scan(NOW);
    assert_eq!(board.providers[0].status, "ready");
    let names = ["state", "lastOutcome", "completionAtMs", "failedAtMs", "nativeUnread", "readStatus", "archived"];
    let mut rows = by_external_id(&board, &names);
    let mut check = |id: &str, wanted: Value| assert_eq!(rows.remove(id).unwrap(), wanted, "{id}");
    check("ses_working", json!(["working", "", NOW - HOUR, 0, false, "read", false]));
    check("ses_stale", json!(["unknown", "", 0, 0, null, "unknown", false]));
    check("ses_done", json!(["idle", "", NOW - 5 * MINUTE, 0, true, "unread", false]));
    check("ses_failed", json!(["idle", "failed", 0, NOW - 6 * MINUTE, false, "read", false]));
    check("ses_stopped", json!(["idle", "stopped", 0, 0, true, "unread", false]));
    check("ses_new", json!(["idle", "", 0, 0, null, "unknown", false]));
    check("ses_archived", json!(["idle", "", NOW - 3 * HOUR, 0, false, "read", true]));
    check("ses_quota", json!(["idle", "limit", 0, NOW - 5 * MINUTE, true, "unread", false]));
    assert!(rows.is_empty(), "{rows:?}");
    let working = find(&board, "ses_working");
    let names = ["workingSinceMs", "subagentCount", "model", "effort", "limitResetsAtMs"];
    assert_eq!(fields(working, &names), json!([NOW - 10 * MINUTE, 1, "anthropic/claude-sonnet-5-5", "absent", 0]));
    assert_eq!(find(&board, "ses_new").text(key::TITLE), "quiet-moth");
    for row in &board.threads {
        let names =
            ["provider", "providerLabel", "canOpen", "appDeepLink", "questionPending", "actionRequired", "chat"];
        assert_eq!(fields(row, &names), json!(["opencode", "OpenCode", false, "", false, false, true]));
        assert_eq!(row.hidden.source_dir.as_deref(), Some(&*home.at("opencode")));
    }
}

/// An `INTEGER` column of SQLite takes `9e999` as an infinite number. The JSON of the row has `null`, but the row still sorts by its real time.
#[test]
fn an_opencode_row_with_an_infinite_time_is_the_first_row() {
    let home = Stores::new(&[("opencode", "opencode")]);
    let rows = ["ses_a", "ses_b", "ses_c"].map(|id| open_code_row(id, json!({}))).concat();
    let endless = "update session_v2 set time_updated = 9e999 where id = 'ses_b';";
    home.sql("opencode/opencode.db", &format!("{OPENCODE_TABLES}{rows}{endless}"));
    // The second scan has the kept row.
    for _ in 0..2 {
        let board = home.scan(NOW);
        let rows = js::parse(&board.to_json()).unwrap()["threads"].clone();
        assert_eq!([&rows[0]["externalId"], &rows[0]["updatedAtMs"]], [&json!("ses_b"), &Value::Null]);
        assert_eq!(board.threads.len(), 3);
    }
}

#[test]
fn opencode_background_counts_end_24_hours_after_the_earliest_counted_start_with_no_database_change() {
    let home = Stores::new(&[("opencode", "opencode")]);
    let subagent = r#"{"content":[{"type":"tool","id":"a","name":"subagent","state":{"status":"running","input":{"background":true},"metadata":{"sessionID":"ses_busy"}}}]}"#;
    let shell = r#"{"content":[{"type":"tool","id":"b","name":"shell","state":{"status":"completed","input":{},"metadata":{"shellID":"sh_open","status":"running"}}}]}"#;
    let sql = [
        open_code_row("ses_main", json!({ "time_idle": NOW - HOUR })),
        open_code_row("ses_busy", json!({ "parent_id": "ses_main", "time_suspended": NOW - MINUTE })),
        open_code_message("ses_main", "assistant", NOW - 23 * HOUR, subagent),
        open_code_message("ses_main", "assistant", NOW - 2 * HOUR, shell),
    ];
    home.sql("opencode/opencode.db", &format!("{OPENCODE_TABLES}{}", sql.concat()));
    let load = |now_ms: i64| {
        let board = home.scan(now_ms);
        let counts = fields(&board.threads[0], &["backgroundCommands", "backgroundAgents"]);
        (counts, board.hidden.next_status_check_at_ms)
    };
    let (first, second) = (NOW + HOUR + 1, NOW + 22 * HOUR + 1);
    assert_eq!(load(NOW), (json!([1, 1]), first as f64));
    assert_eq!(load(first - 1), (json!([1, 1]), first as f64));
    assert_eq!(load(first), (json!([1, "absent"]), second as f64));
    let (counts, next) = load(second);
    assert_eq!((counts, next > second as f64), (json!(["absent", "absent"]), true));
}

#[test]
fn opencode_shows_bridge_questions_and_approvals_only_for_a_live_receiver() {
    let home = Stores::new(&[("opencode", "opencode")]);
    home.sql(
        "opencode/opencode.db",
        &format!("{OPENCODE_TABLES}{}{}", open_code_row("ses_asb1", json!({})), open_code_row("ses_asb2", json!({}))),
    );
    let state = default_open_code_state_dir(&Env::new(), home.home());
    let database = format!("{state}/plugin-state/asb-bridge/{}.sqlite", open_code_bridge_id("ses_asb1"));
    fs::create_dir_all(dirname(&database)).unwrap();
    let writer = Connection::open(&database).unwrap();
    let (pid, start) = (std::process::id(), process_start(std::process::id()).unwrap());
    let tables = format!(
        "create table messages(id integer primary key, peer_id text, direction text, text text, status text, created_at integer, kind text);
         create table receiver(singleton integer primary key, pid integer not null, proc_start text not null);
         create table runtime(singleton integer primary key, status text not null, mode text not null, approvals integer not null default 0,
             questions integer not null default 0, approval_at integer, question_at integer);
         insert into receiver values (1, {pid}, '{start}');
         insert into runtime values (1, 'busy', 'prompting', 2, 1, {}, {});",
        NOW - 2 * MINUTE,
        NOW - MINUTE
    );
    writer.execute_batch(&tables).unwrap();
    let scan = || {
        home.stamp(&database);
        let board = home.scan(NOW);
        let row = find(&board, "ses_asb1").clone();
        assert_eq!(fields(find(&board, "ses_asb2"), &["state", "questionPending"]), json!(["idle", false]));
        let hidden = &row.hidden;
        let sessions = (hidden.opencode_approval_sessions.len(), hidden.opencode_question_sessions.len());
        (fields(&row, &["state", "questionPending", "actionRequired"]), sessions)
    };
    // The question can hide the permission dialog, so the row asks for no action of its own.
    assert_eq!(scan(), (json!(["waiting", true, false]), (1, 1)));
    writer.execute_batch("update runtime set questions = 0, question_at = null").unwrap();
    assert_eq!(scan(), (json!(["waiting", false, true]), (1, 0)));
    writer
        .execute_batch(&format!(
            "update runtime set approvals = 0, approval_at = null, questions = 1, question_at = {NOW}"
        ))
        .unwrap();
    assert_eq!(scan(), (json!(["waiting", true, null]), (0, 1)));
    // A PID with another start time gives no wait.
    writer.execute_batch(&format!("update receiver set proc_start = '{start}0'")).unwrap();
    assert_eq!(scan(), (json!(["idle", false, false]), (0, 0)));
}

// Pi, mcode, and agy

#[test]
fn pi_rows_follow_the_live_record_and_a_file_alone_is_never_working() {
    let home = Stores::new(&[("pi", "sessions")]);
    let id = |number: usize| format!("{number:08}-0000-4000-8000-000000000000");
    let entry = |minute: i64, message: Value| json!({ "type": "message", "id": format!("a{minute}"), "parentId": null, "timestamp": iso(NOW - HOUR + minute * MINUTE), "message": message });
    let session = |number: usize, last: Option<&str>| {
        let start = json!({ "type": "session", "version": 3, "id": id(number), "timestamp": iso(NOW - HOUR), "cwd": "/work/demo" });
        let mut entries = vec![start, entry(0, json!({ "role": "user", "content": "hi" }))];
        entries.extend(last.map(|reason| {
            entry(
                2,
                json!({ "role": "assistant", "content": [{ "type": "text", "text": "Done." }], "stopReason": reason }),
            )
        }));
        home.write(&format!("sessions/--work-demo--/{number}.jsonl"), jsonl(&entries), NOW - MINUTE);
    };
    session(1, Some("stop"));
    session(2, Some("error"));
    session(3, None);
    session(4, Some("toolUse"));
    let names = [
        "state",
        "reason",
        "lastOutcome",
        "failedAtMs",
        "completionAtMs",
        "chat",
        "providerLabel",
        "canFocus",
        "canOpen",
    ];
    let row = |state: &str, reason: &str| json!([state, reason, "", 0, 0, true, "Pi", "absent", false]);
    let (ended, not_live) = ("The last task ended.", "No live Pi process is known for this session.");
    let rows = by_external_id(&home.scan(NOW), &names);
    assert_eq!((&rows[&id(1)], &rows[&id(2)]), (&row("idle", ended), &row("idle", ended)));
    assert_eq!((&rows[&id(3)], &rows[&id(4)]), (&row("unknown", not_live), &row("unknown", not_live)));
    // The records of the ASB extension in a live Pi, which is this process here.
    let (pid, start) = (std::process::id(), process_start(std::process::id()).unwrap());
    let record = |number: usize, extra: Value| {
        let record = json!({ "sessionId": id(number), "sessionFile": "/x.jsonl", "cwd": "/work/demo", "state": "idle", "lastOutcome": "",
            "stateAtMs": NOW - 30_000, "piPid": pid, "piStartTicks": start, "receiver": true });
        home.write(&format!(".local/state/asb/pi/{}.json", id(number)), with(&record, extra).to_string(), NOW);
    };
    record(1, json!({ "lastOutcome": "failed" }));
    record(2, json!({ "lastOutcome": "done" }));
    record(3, json!({ "state": "working" }));
    record(4, json!({ "state": "working", "piStartTicks": format!("{start}0") }));
    let board = home.scan(NOW);
    let rows = by_external_id(&board, &["state", "reason", "lastOutcome"]);
    assert_eq!(rows[&id(1)], json!(["idle", "The last task failed.", "failed"]));
    assert_eq!(rows[&id(2)], json!(["idle", ended, ""]));
    assert_eq!(rows[&id(3)], json!(["working", "The Pi session works on a task.", ""]));
    assert_eq!(rows[&id(4)], json!(["unknown", not_live, ""]));
    let live = |number: usize| find(&board, &format!("pi:{}", id(number))).hidden.pi_live;
    assert_eq!([1, 2, 3, 4].map(live), [true, true, true, false]);
}

#[test]
fn the_source_loader_keeps_mcode_and_agy_labels() {
    let home = Stores::new(&[("mcode", "mcode"), ("antigravity", ".local/state/asb/agy")]);
    let id = format!("mvs_{}", "1".repeat(32));
    let sql = format!(
        "create table local_runtime_sessions (session_id text primary key, workspace_dir text, title text, status text, archived integer,
             visibility text, session_kind text, session_type text, parent_session_id text, created_at_ms integer, updated_at_ms integer,
             extra_data_json text, history_relative_dir text, columnar_version integer, record_json text);
         create table local_runtime_session_locks (session_id text primary key, owner_id text, owner_kind text, acquired_at_ms integer, expires_at_ms integer);
         create table questionnaire_requests (request_id text primary key, session_id text, status text, created_at integer, request_json text);
         insert into local_runtime_sessions values ('{id}', '/work/demo', 'Session', 'idle', 0, 'visible', 'conversation', 'main', null, {NOW}, {NOW},
             '{{}}', '2026/12/17/session-1', 3, 'PRIVATE_RECORD');"
    );
    home.sql("mcode/v2/sqlite/runtime-state.sqlite", &sql);
    let record = json!({ "conversationId": ID, "workspace": home.at("ws"), "state": "done", "stateAtMs": NOW - MINUTE, "createdAtMs": NOW - 5 * MINUTE });
    home.write(&format!(".local/state/asb/agy/{ID}.json"), record.to_string(), NOW - MINUTE);
    let board = home.scan(NOW);
    assert!(board.providers.iter().all(|provider| provider.status == "ready"), "{:?}", board.providers);
    let names = ["sourceId", "providerLabel", "surface", "canOpen", "chat"];
    let rows = by_external_id(&board, &names);
    assert_eq!(rows[&id], json!(["mcode", "MiniMax Code", "cli", false, true]));
    assert_eq!(rows[ID], json!(["antigravity", "Antigravity CLI", "cli", false, "absent"]));
    let json = board.to_json();
    assert!(!json.contains("PRIVATE_RECORD") && !json.contains("session-1"), "{json}");
}

// Claude Code CLI and the claude.ai cache

fn cli_record(session_id: &str, kind: &str, at_ms: i64, message: Value) -> Value {
    json!({ "type": kind, "timestamp": iso(at_ms), "sessionId": session_id, "cwd": "/work/cli", "entrypoint": "cli", "message": message })
}

/// The transcript of a CLI session whose prompt came `ago` ms before `NOW`, with a final answer when it `is_done`.
fn cli_transcript(home: &Stores, session_id: &str, ago: i64, is_done: bool) {
    let answer =
        json!({ "role": "assistant", "model": "claude-opus-4-7", "stop_reason": "end_turn", "content": "Done." });
    let mut records =
        vec![cli_record(session_id, "user", NOW - ago, json!({ "role": "user", "content": "Secret prompt text" }))];
    records.extend(is_done.then(|| cli_record(session_id, "assistant", NOW - ago + 1000, answer)));
    home.write(&format!("projects/project/{session_id}.jsonl"), jsonl(&records), NOW - ago);
}

#[test]
fn claude_cli_rows_come_from_live_registry_records_and_recent_cli_transcripts_only() {
    let home = Stores::new(&[("claude-desktop-code", "app")]);
    cli_transcript(&home, "live", 60_000, true);
    cli_transcript(&home, "recent", DAY, true);
    cli_transcript(&home, "old", 8 * DAY, true);
    home.live_record(
        "sessions",
        json!({ "sessionId": "live", "name": "Registry name", "bridgeSessionId": "session_01Bridge" }),
    );
    let board = home.scan(NOW);
    let rows = by_external_id(&board, &["id", "title", "state", "surface", "canOpen", "model", "effort", "chat"]);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        rows["live"],
        json!(["cli:live", "Registry name", "idle", "cli", false, "claude-opus-4-7", "absent", true])
    );
    assert_eq!(rows["recent"].as_array().unwrap()[2..5], [json!("idle"), json!("cli"), json!(false)]);
    assert!(!board.to_json().contains("Secret prompt"));
    assert_eq!(find(&board, "cli:live").hidden.cli_session_ids, Some(vec!["live".to_owned()]));
    // The recent session leaves the board 7 days after its last turn.
    assert_eq!(board.hidden.next_status_check_at_ms, (NOW - DAY + 1000 + 7 * DAY + 1) as f64);
    // A registry `waiting` record gives Waiting after its grace of 10 s.
    let waiting = |ago: i64| {
        home.live_record("sessions", json!({ "sessionId": "live", "status": "waiting", "waitingFor": "permission prompt", "statusUpdatedAt": NOW - ago }));
        by_external_id(&home.scan(NOW), &["state", "reason", "actionRequired"])["live"].clone()
    };
    assert_eq!(waiting(1000)[0], "idle");
    assert_eq!(waiting(10_000), json!(["waiting", "Claude waits for your permission.", true]));
    // With no transcript, the session has no task yet.
    home.live_record("sessions", json!({ "sessionId": "new" }));
    let new = by_external_id(&home.scan(NOW), &["state", "reason", "title", "cwd"])["new"].clone();
    assert_eq!(new, json!(["idle", "The CLI session has no task yet.", "Claude Code session new", "/work/live"]));
}

#[test]
fn a_claude_cli_card_with_an_open_task_is_unknown_when_no_live_process_has_its_session_and_the_fast_scan_stops() {
    let check = |ago: i64, session_id: &str| {
        let home = Stores::new(&[("claude-desktop-code", "app")]);
        cli_transcript(&home, "open", ago, false);
        home.live_record("sessions", json!({ "sessionId": session_id, "entrypoint": "claude-desktop" }));
        let board = home.scan(NOW);
        let row = board.threads.iter().find(|row| row.text(key::EXTERNAL_ID) == "open").unwrap();
        (fields(row, &["state", "processEnded"]), board.refresh_interval_ms)
    };
    assert_eq!(check(60_000, "other"), (json!(["unknown", true]), 5_000));
    // A live process of another entrypoint still runs the session.
    assert_eq!(check(60_000, "open"), (json!(["working", "absent"]), 2_000));
    // A turn of the last seconds can come before the registry record that names its session.
    assert_eq!(check(2_000, "other"), (json!(["working", "absent"]), 2_000));
}

#[test]
fn a_desktop_read_failure_other_than_enoent_keeps_a_warning_with_cli_rows() {
    let home = Stores::new(&[("claude-desktop-code", "app")]);
    cli_transcript(&home, "cli-only", 60_000, true);
    // The folder is there, but its list is a file.
    write(&home.at("app/claude-code-sessions"), "synthetic");
    let board = home.scan(NOW);
    let entry = &board.providers[0];
    assert_eq!((entry.status, &*entry.message), ("warning", "Some claude-desktop-code session files cannot be read."));
    assert_eq!(ids(&board), ["cli:cli-only"]);
}

/// "a dashboard scan shares each real live registry folder across Claude sources and loaders": the rows; `asb-core` counts the reads.
#[test]
fn two_claude_sources_with_one_registry_folder_give_one_row_of_a_live_session() {
    let home = Stores::new(&[("claude-desktop-code", "one/app"), ("claude-desktop-code", "two/app")]);
    home.live_record("one/sessions", json!({ "sessionId": "shared-cli", "name": "Shared CLI" }));
    fs::create_dir_all(home.at("two")).unwrap();
    std::os::unix::fs::symlink(home.at("one/sessions"), home.at("two/sessions")).unwrap();
    for app in ["one/projects", "two/projects", "one/app", "two/app"] {
        fs::create_dir_all(home.at(app)).unwrap();
    }
    let ids = ["first", "second"];
    let sources: Vec<AppSource> = home
        .sources
        .iter()
        .zip(ids)
        .map(|(source, id)| AppSource::from_fields(&with(&source.to_json().to_value(), json!({ "id": id }))))
        .collect();
    for _ in 0..2 {
        let board = run(load(&home.loader, &sources, NOW));
        assert_eq!(board.threads.len(), 1);
        let row = &board.threads[0];
        assert_eq!(
            fields(row, &["externalId", "title", "surface", "state", "sourceId"]),
            json!(["shared-cli", "Shared CLI", "cli", "idle", "first"])
        );
        // No listing has a transcript, so its origin is not known.
        assert!(row.hidden.shared_cli);
    }
}

/// "a woken Desktop session stays one Working row: its hidden process adds no CLI row"
#[test]
fn the_hidden_process_of_a_woken_desktop_session_adds_no_cli_row() {
    let home = Stores::new(&[("claude-desktop-code", "app")]);
    let session = json!({ "sessionId": LOCAL_ID, "cliSessionId": ID, "title": "Made-up desktop task", "cwd": "/work", "model": "claude-x",
        "permissionMode": "acceptEdits", "createdAt": NOW - 120_000, "lastActivityAt": NOW - 2000 });
    home.write(&format!("app/claude-code-sessions/{LOCAL_ID}.json"), session.to_string(), NOW);
    let prompt = cli_record(ID, "user", NOW - 2000, json!({ "role": "user", "content": "Made-up prompt" }));
    home.write(
        &format!("projects/work/{ID}.jsonl"),
        jsonl(&[with(&prompt, json!({ "entrypoint": "claude-desktop" }))]),
        NOW,
    );
    home.live_record(
        "sessions",
        json!({ "sessionId": ID, "name": "wake-fake", "entrypoint": "sdk-cli", "kind": "print", "status": "busy" }),
    );
    let board = home.scan(NOW);
    assert_eq!(
        by_external_id(&board, &["surface", "state"]),
        HashMap::from([(LOCAL_ID.to_owned(), json!(["app", "working"]))])
    );
    let hidden = &board.threads[0].hidden;
    let launch = hidden.wake_launch.as_ref().unwrap();
    assert_eq!((&*launch.permission_mode, &*launch.model), ("acceptEdits", "claude-x"));
    assert_eq!(hidden.cli_session_ids, Some(vec![ID.to_owned()]));
}

/// The rows of `question-text`: only `/api/dashboard?text=1` sends the hidden text.
#[test]
fn the_question_text_is_hidden_in_the_row_only_while_the_phone_text_switch_is_on() {
    let home = Stores::new(&[("claude-desktop-code", "app")]);
    let question = "Synthetic question?";
    let ask = json!({ "role": "assistant", "content": [{ "type": "tool_use", "id": "ask-1", "name": "AskUserQuestion",
        "input": { "questions": [{ "question": question }] } }] });
    let prompt = cli_record("s1", "user", NOW - 60_000, json!({ "role": "user", "content": "Synthetic task" }));
    home.append("projects/project/s1.jsonl", &[prompt, cli_record("s1", "assistant", NOW - 30_000, ask)]);
    let scan = || {
        let mut board = home.scan(NOW);
        let json = board.to_json();
        assert!(!json.contains(question), "{json}");
        (json, board.threads.remove(0))
    };
    let (before, row) = scan();
    assert_eq!((fields(&row, &["questionPending"]), row.hidden.question_text), (json!([true]), None));
    assert_eq!(row.hidden.question_sessions, ["s1"]);
    home.claude.local.use_question_text(true);
    // The text switch makes each row again: a row of the last scan has no text.
    let (json, row) = scan();
    assert_eq!((json, row.hidden.question_text.as_deref()), (before.clone(), Some(question)));
    home.claude.local.use_question_text(false);
    assert_eq!(scan().1.hidden.question_text, None);
    home.claude.local.use_question_text(true);
    let answer =
        json!({ "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "ask-1", "content": "ok" }] });
    home.append("projects/project/s1.jsonl", &[cli_record("s1", "user", NOW - 10_000, answer)]);
    let (_, answered) = scan();
    assert_eq!((fields(&answered, &["questionPending"]), answered.hidden.question_text), (json!([false]), None));
}

/// The name of the entry of `1/0/https://claude.ai/v1/code/sessions?limit=100` in the cache of the Claude app, from its SHA-1.
const CACHE_KEY: &str = "1/0/https://claude.ai/v1/code/sessions?limit=100";
const CACHE_FILE: &str = "app/Cache/Cache_Data/cb1ff710556d7743_0";

pub(super) fn remote_session(id: &str, extra: Value) -> Value {
    let row = json!({ "id": id, "title": "Remote task", "created_at": iso(NOW - 10_000), "updated_at": iso(NOW), "last_event_at": iso(NOW),
        "environment_kind": "bridge", "connection_status": "connected", "status": "active", "worker_status": "running", "unread": true });
    with(&row, extra)
}

impl Stores {
    fn append(&self, part: &str, records: &[Value]) {
        append(&self.at(part), jsonl(records));
        set_file_time(&self.at(part), NOW);
    }

    /// A list of claude.ai sessions in the cache of the app.
    pub(super) fn remote_sessions(&self, sessions: &[Value], at_ms: i64) {
        use base64::Engine as _;
        let token = base64::prelude::BASE64_STANDARD.encode((i128::from(at_ms) * 1_000_000).to_string());
        let mut body = GzEncoder::new(Vec::new(), Compression::default());
        body.write_all(json!({ "data": sessions, "resume_token": token }).to_string().as_bytes()).unwrap();
        let headers = b"HTTP/1.1 200 OK\0";
        let mut bytes = 0xfcfb_6d1b_a772_5c30_u64.to_le_bytes().to_vec();
        bytes.extend(5_u32.to_le_bytes());
        bytes.extend((CACHE_KEY.len() as u32).to_le_bytes());
        bytes.extend([0; 8]);
        bytes.extend(CACHE_KEY.as_bytes());
        bytes.extend(body.finish().unwrap());
        bytes.extend(0xf4fa_6f45_970d_41d8_u64.to_le_bytes());
        bytes.extend([0; 16]);
        bytes.extend(headers);
        bytes.extend([7; 32]);
        bytes.extend(0xf4fa_6f45_970d_41d8_u64.to_le_bytes());
        bytes.extend(2_u32.to_le_bytes());
        bytes.extend([0; 4]);
        bytes.extend((headers.len() as u32).to_le_bytes());
        bytes.extend([0; 4]);
        self.write(CACHE_FILE, bytes, at_ms);
    }
}

#[test]
fn remote_states_require_explicit_fresh_metadata_and_cloud_does_not_require_a_bridge_connection() {
    let home = Stores::new(&[("claude-desktop-code", "app")]);
    let sessions = [
        ("cse_01Running", json!({}), "working"),
        ("cse_01Waiting", json!({ "worker_status": "requires_action" }), "waiting"),
        ("cse_01Idle", json!({ "worker_status": "idle" }), "idle"),
        ("cse_01Unknown", json!({ "worker_status": "WORKER_STATUS_UNSPECIFIED" }), "unknown"),
        ("cse_01Disconnected", json!({ "connection_status": "disconnected" }), "unknown"),
        ("cse_01Cloud", json!({ "environment_kind": "anthropic_cloud", "connection_status": null }), "working"),
        ("cse_01Archived", json!({ "status": "archived", "worker_status": "idle" }), "idle"),
        ("cse_01Failed", json!({ "status": "failed", "worker_status": "idle" }), "idle"),
    ];
    // The cloud can be a little ahead of the clock of this PC.
    let rows: Vec<Value> = sessions.iter().map(|(id, extra, _)| remote_session(id, extra.clone())).collect();
    home.remote_sessions(&rows, NOW + 30_000);
    let board = home.scan(NOW);
    let states = by_external_id(&board, &["state"]);
    for (id, _, state) in &sessions {
        assert_eq!(states[*id], json!([state]), "{id}");
    }
    let row = |id: &str, names: &[&str]| by_external_id(&board, names)[id].clone();
    assert_eq!(row("cse_01Failed", &["lastOutcome", "failedAtMs", "completionAtMs"]), json!(["failed", NOW, 0]));
    assert_eq!(row("cse_01Archived", &["archived"]), json!([true]));
    let names = ["workingSinceMs", "cwd", "projectName", "remoteCache", "canOpen", "appDeepLink", "chat"];
    assert_eq!(
        row("cse_01Running", &names),
        json!([0, "", "No project", true, true, "claude://code/cse_01Running", "absent"])
    );
    assert_eq!(board.refresh_interval_ms, 2_000);
    let stale = home.scan(NOW + 7 * HOUR);
    assert!(stale.threads.iter().all(|row| fields(row, &["state", "nativeUnread"]) == json!(["unknown", null])));
    assert_eq!(stale.refresh_interval_ms, 5_000);
}

#[test]
fn the_default_source_merges_local_aliases_and_keeps_each_source_on_failure() {
    let home = Stores::new(&[("claude-desktop-code", "app")]);
    home.remote_sessions(
        &[remote_session("session_01Twin", json!({})), remote_session("cse_01Remote", json!({}))],
        NOW,
    );
    let external = |board: &Board| {
        let mut ids: Vec<String> = board.threads.iter().map(|row| row.text(key::EXTERNAL_ID).to_owned()).collect();
        ids.sort();
        ids
    };
    let remote_only = home.scan(NOW);
    assert_eq!((external(&remote_only).len(), remote_only.providers[0].status), (2, "ready"));
    let session = json!({ "sessionId": LOCAL_ID, "title": "Local task", "bridgeSessionIds": ["session_01Twin"] });
    home.write(&format!("app/claude-code-sessions/{LOCAL_ID}.json"), session.to_string(), NOW);
    let mixed = home.scan(NOW);
    assert_eq!(external(&mixed), ["cse_01Remote", LOCAL_ID]);
    assert!(!mixed.to_json().contains("bridgeSessionIds"));
    // The cache folder is a file: the local rows stay, with a warning.
    fs::remove_dir_all(home.at("app/Cache/Cache_Data")).unwrap();
    write(&home.at("app/Cache/Cache_Data"), "not a directory");
    let local_only = home.scan(NOW);
    assert_eq!((external(&local_only), local_only.providers[0].status), (vec![LOCAL_ID.to_owned()], "warning"));
}

#[test]
fn desktop_bridge_session_aliases_match_cse_cache_ids_and_keep_the_local_row_identity() {
    let home = Stores::new(&[("claude-desktop-code", "app")]);
    let config_id = "local_123e4567-e89b-12d3-a456-426614174001";
    let config_aliases = ["First", "Second", "Previous", "Current"].map(|name| format!("session_01Config{name}"));
    for (id, number, title, cwd, aliases) in [
        (LOCAL_ID, 10, "Build task", "/work/build", json!(["session_01Build"])),
        (config_id, 11, "Config task", "/work/config", json!(config_aliases)),
    ] {
        let session = json!({ "sessionId": id, "cliSessionId": uuid(number), "title": title, "cwd": cwd, "bridgeSessionIds": aliases,
            "lastActivityAt": NOW - MINUTE, "authorization": "forbidden-local-token", "config": { "secret": "forbidden-config" } });
        home.write(&format!("app/claude-code-sessions/account/organization/{id}.json"), session.to_string(), NOW);
    }
    let cloud = json!({ "title": "Config task", "environment_kind": "anthropic_cloud", "connection_status": null });
    let sessions = [
        ("cse_01Build", json!({ "title": "Build task" })),
        ("cse_01ConfigPrevious", json!({ "title": "Config task" })),
        ("cse_01ConfigCurrent", json!({ "title": "Config task" })),
        ("cse_01Distinct", json!({ "title": "Build task" })),
        ("cse_01Cloud", cloud),
    ];
    home.remote_sessions(&sessions.map(|(id, extra)| remote_session(id, extra)), NOW);
    let board = home.scan(NOW);
    let rows = by_external_id(&board, &["cwd", "state", "appDeepLink"]);
    let link = |id: &str| format!("claude://code/continue?session={id}");
    let wanted = HashMap::from([
        (LOCAL_ID.to_owned(), json!(["/work/build", "unknown", link(LOCAL_ID)])),
        (config_id.to_owned(), json!(["/work/config", "unknown", link(config_id)])),
        ("cse_01Distinct".to_owned(), json!(["", "working", "claude://code/cse_01Distinct"])),
        ("cse_01Cloud".to_owned(), json!(["", "working", "claude://code/cse_01Cloud"])),
    ]);
    assert_eq!(rows, wanted);
    let json = board.to_json();
    assert!(!json.contains("bridgeSessionIds") && !json.contains("forbidden"), "{json}");
}

#[test]
fn a_cli_session_with_remote_control_and_its_cloud_row_give_one_cli_row() {
    let home = Stores::new(&[("claude-desktop-code", "app")]);
    fs::create_dir_all(home.at("projects")).unwrap();
    home.live_record(
        "sessions",
        json!({ "sessionId": "cli-remote", "name": "CLI task", "bridgeSessionId": "session_01Rc" }),
    );
    home.remote_sessions(&[remote_session("cse_01Rc", json!({}))], NOW);
    assert_eq!(ids(&home.scan(NOW)), ["cli:cli-remote"]);
}

/// "large compressed watches leave the event loop responsive during decode and parse": the reads run on blocking threads.
#[test]
fn a_slow_read_of_one_source_does_not_stop_the_engine_or_the_other_sources() {
    let home = TempDir::new().unwrap();
    let home = home.path().to_str().unwrap();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let codex = FakeReader::new(move |_, _| {
        wait.lock().unwrap().recv().unwrap();
        Ok(Loaded::default())
    });
    let (done, claude_done) = tokio::sync::oneshot::channel();
    let done = Mutex::new(Some(done));
    let claude = FakeReader::new(move |_, _| {
        _ = done.lock().unwrap().take().unwrap().send(());
        Ok(Loaded::default())
    });
    let loader = Loader::new(Readers { codex, claude, ..no_readers() }, no_tools(home));
    let sources = [source("codex", home), source("claude-desktop-code", home)];
    run(async {
        let scan = load(&loader, &sources, NOW);
        let other = async {
            claude_done.await.unwrap();
            tokio::task::yield_now().await;
            release.send(()).unwrap();
        };
        let (board, ()) = tokio::join!(scan, other);
        assert_eq!(board.providers.len(), 2);
    });
}
