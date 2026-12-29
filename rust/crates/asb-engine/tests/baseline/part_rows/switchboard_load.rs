//! `test/switchboard.test.mjs`: the scans of the sources. The opens, the pending marks, and the server are in later parts.

use std::sync::atomic::{AtomicUsize, Ordering};

use asb_core::opencode_app::{cached_open_code_rune_handler, invalidate_open_code_rune};
use asb_core::pi::PiReader;
use asb_core::sources::{AppSourceRegistry, RegistryOptions};

use super::*;

fn open_code_thread(id: &str, extra: Value) -> Value {
    let fields = json!({
        "id": id, "externalId": id, "provider": "opencode", "source": "opencode-db", "title": id, "cwd": "/work/folder",
        "updatedAtMs": NOW, "lifecycleRunning": false,
    });
    with(&fields, extra)
}

/// The states of the sources by ID.
fn statuses(board: &Board) -> Vec<(&str, &str)> {
    board.providers.iter().map(|provider| (&*provider.id, provider.status)).collect()
}

fn status_of<'a>(board: &'a Board, id: &str) -> &'a str {
    board.providers.iter().find(|provider| provider.id == id).unwrap().status
}

/// The sources of a new home.
fn default_sources(home: &str) -> Vec<AppSource> {
    let options =
        RegistryOptions { discover_personal: false, ..RegistryOptions::new(home, &Env::new(), Platform::CURRENT) };
    AppSourceRegistry::new(&options).unwrap().read()
}

#[test]
fn each_dashboard_provider_entry_carries_its_app_provider_and_profile_color() {
    let home = TempDir::new().unwrap();
    let sources = [
        json!({ "id": "codex-one", "provider": "codex", "label": "Codex Account One", "color": "#8296b4" }),
        json!({ "id": "claude-two", "provider": "claude-desktop-code", "label": "Claude Account Two", "color": "#a28caa" }),
        json!({ "id": "opencode", "provider": "opencode", "label": "OpenCode" }),
    ];
    let shared = json!({ "enabled": true, "builtin": true, "showMarker": true, "dataDir": "/tmp/made-up" });
    let sources = sources.map(|fields| AppSource::from_fields(&with(&fields, shared.clone())));
    let loader = Loader::new(no_readers(), no_tools(home.path().to_str().unwrap()));
    let board = run(load(&loader, &sources, NOW));
    let entries: Vec<_> = board
        .providers
        .iter()
        .map(|entry| (&*entry.id, entry.provider.as_deref().unwrap(), entry.color.clone().unwrap()))
        .collect();
    assert_eq!(entries[0], ("codex-one", "codex", "#8296b4".to_owned()));
    assert_eq!(entries[1], ("claude-two", "claude-desktop-code", "#a28caa".to_owned()));
    assert_eq!(entries[2].1, "opencode");
    let color = entries[2].2.strip_prefix('#').unwrap();
    assert!(color.len() == 6 && color.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

/// A Codex home with a state database.
struct Codex {
    home: Home,
}

impl Codex {
    fn new(threads: &[(&str, String, bool)]) -> Self {
        let home = Home::new(&[("codex", "codex")]);
        fs::create_dir_all(home.at("codex")).unwrap();
        let database = rusqlite::Connection::open(home.at("codex/state_9.sqlite")).unwrap();
        database
            .execute_batch(
                "create table threads (id text primary key, rollout_path text, created_at integer, updated_at integer,
                   created_at_ms integer, updated_at_ms integer, source text, cwd text, title text, archived integer,
                   thread_source text, model text, reasoning_effort text)",
            )
            .unwrap();
        for (id, source, archived) in threads {
            let is_root = source == "vscode";
            let (cwd, title) =
                if is_root { ("/work/ASB", "Root") } else { ("/private-child-folder", "private child title") };
            let kind = if is_root { "user" } else { "subagent" };
            let insert =
                "insert into threads (id, source, cwd, title, thread_source, archived, updated_at_ms, rollout_path)
                values (?, ?, ?, ?, ?, ?, ?, ?)";
            let rollout = home.at(&Self::rollout(id));
            database.execute(insert, (id, source, cwd, title, kind, archived, NOW, rollout)).unwrap();
        }
        Self { home }
    }

    fn rollout(id: &str) -> String {
        format!("codex/rollout-private-child-{id}.jsonl")
    }

    fn end(&self, id: &str, events: &[(&str, i64)]) {
        let events =
            events.iter().map(|(kind, offset)| json!({ "timestamp": iso(NOW + offset), "payload": { "type": kind } }));
        self.home.append(&Self::rollout(id), &events.collect::<Vec<_>>());
    }
}

#[test]
fn codex_roots_read_linked_nested_lifecycle_hold_completion_and_ignore_archived_or_unrelated_work() {
    let id = |last: usize| format!("123e4567-e89b-12d3-a456-42661417400{last}");
    let (child, nested, archived, unrelated, orphan, internal) = (id(1), id(2), id(3), id(4), id(5), id(6));
    let child_of = |parent: &str| json!({ "subagent": { "thread_spawn": { "parent_thread_id": parent } } }).to_string();
    let codex = Codex::new(&[
        (ID, "vscode".to_owned(), false),
        (&child, child_of(ID), false),
        (&nested, child_of(&child), false),
        (&archived, child_of(ID), true),
        (&unrelated, child_of("absent-root"), false),
        (&internal, "subagent".to_owned(), false),
    ]);
    codex.end(ID, &[("task_started", -10_000), ("task_complete", -8_000)]);
    codex.end(&child, &[("task_started", -7_000), ("task_complete", -6_000)]);
    codex.end(&nested, &[("task_started", -5_000)]);
    let call = json!({ "type": "function_call", "name": "exec_command", "arguments": "private child prompt" });
    let call = json!({ "timestamp": iso(NOW - 4_000), "type": "response_item", "payload": call });
    codex.home.append(&Codex::rollout(&nested), &[call]);
    for other in [&archived, &unrelated, &orphan, &internal] {
        codex.end(other, &[("task_started", -1_000)]);
    }
    let database = fs::read(codex.home.at("codex/state_9.sqlite")).unwrap();

    let active = codex.home.scan(NOW);
    let names = ["state", "workingSinceMs", "completionAtMs"];
    assert_eq!(ids(&active), [ID]);
    assert_eq!(fields(&active.threads[0], &names), json!(["working", NOW - 5_000, 0]));
    assert_eq!(active.refresh_interval_ms, 2_000);
    assert_eq!(next_check(&active), (6 * HOUR - 4_000 + 1) as f64);
    let json = active.to_json();
    for private in ["private child", "private-child", "absent-root", &child, &nested, &archived, &orphan, &internal] {
        assert!(!json.contains(private), "{private}");
    }
    let row = |offset| fields(&codex.home.row(offset), &names);
    assert_eq!(row(2_000), json!(["working", NOW - 5_000, 0]));
    assert_eq!(row(7 * HOUR), json!(["unknown", 0, 0]));
    codex.end(&nested, &[("task_complete", 100)]);
    let complete = codex.home.scan(NOW + 100);
    assert_eq!(fields(&complete.threads[0], &names), json!(["idle", 0, NOW + 100]));
    assert_eq!(complete.refresh_interval_ms, 5_000);
    codex.end(&nested, &[("task_started", 200)]);
    codex.end(ID, &[("task_started", 210), ("task_complete", 220)]);
    assert_eq!(row(220), json!(["working", NOW + 200, 0]));
    codex.end(&nested, &[("turn_cancelled", 230)]);
    assert_eq!(
        fields(&codex.home.row(230), &["state", "completionAtMs", "lastOutcome"]),
        json!(["idle", 0, "stopped"])
    );
    codex.end(&nested, &[("task_started", 240), ("task_complete", 250)]);
    assert_eq!(row(250), json!(["idle", 0, NOW + 250]));
    let error = json!({ "message": "Synthetic terminal error", "codex_error_info": "other" });
    let failed = json!({ "timestamp": iso(NOW + 270), "payload": { "type": "task_complete", "error": error } });
    codex.end(&nested, &[("task_started", 260)]);
    codex.home.append(&Codex::rollout(&nested), &[failed]);
    let failed = codex.home.scan(NOW + 270);
    let outcome = fields(&failed.threads[0], &["state", "lastOutcome", "failedAtMs", "completionAtMs"]);
    assert_eq!(outcome, json!(["idle", "failed", NOW + 270, 0]));
    assert!(!failed.to_json().contains("Synthetic terminal error"));
    // A child log that is gone.
    fs::remove_file(codex.home.at(&Codex::rollout(&nested))).unwrap();
    assert_eq!(row(300), json!(["unknown", 0, 0]));
    fs::remove_file(codex.home.at(&Codex::rollout(&child))).unwrap();
    codex.end(&child, &[("task_started", -7 * HOUR)]);
    codex.end(ID, &[("task_started", 310)]);
    assert_eq!(row(310), json!(["working", NOW + 310, 0]));
    codex.end(ID, &[("task_complete", 320)]);
    assert_eq!(codex.home.state(320), "unknown");
    codex.end(&nested, &[("task_complete", 330)]);
    assert_eq!(codex.home.state(330), "unknown");
    codex.end(&child, &[("task_cancelled", 340)]);
    assert_eq!(row(340), json!(["idle", 0, 0]));
    assert_eq!(fs::read(codex.home.at("codex/state_9.sqlite")).unwrap(), database);
}

#[test]
fn a_local_opencode_row_opens_in_the_opencode_app_when_its_desktop_file_has_the_window_class() {
    let home = TempDir::new().unwrap();
    let home = home.path().to_str().unwrap();
    // Made-up application folders only: the official app (its dev channel) registers the scheme `opencode`.
    let desktop_file = |name: &str, class: &str| {
        let text = format!(
            "[Desktop Entry]\nType=Application\nName={name}\nExec=/made-up/{name} %u\nMimeType=x-scheme-handler/opencode;\nStartupWMClass={class}\n"
        );
        write(&at(home, &format!("data/applications/{name}.desktop")), text);
    };
    desktop_file("opencode-dev", "ai.opencode.desktop.dev");
    let env = Env::from_iter([
        ("XDG_DATA_HOME".to_owned(), at(home, "data")),
        ("XDG_DATA_DIRS".to_owned(), at(home, "no-system")),
    ]);
    let row = |programs: Option<OpenCodePrograms>| {
        invalidate_open_code_rune();
        let threads = json!([open_code_thread("ses_app", json!({ "cwd": home }))]);
        let (env, rune_env, rune_home) = (env.clone(), env.clone(), home.to_owned());
        let find_rune = move || cached_open_code_rune_handler(&rune_env, &rune_home, Platform::Linux, NOW);
        let tools = LoadTools {
            env,
            find_rune: Arc::new(find_rune),
            find_programs: Arc::new(move || Ok(programs.clone())),
            ..no_tools(home)
        };
        let loader = Loader::new(Readers { opencode: FakeReader::of(&threads), ..no_readers() }, tools);
        let board = run(load(&loader, &[source("opencode", home)], NOW));
        fields(&board.threads[0], &["canOpen", "opensInRune", "opensInKitty"])
    };
    assert_eq!(row(None), json!([true, true, "absent"]));
    // Another app that claims `opencode://` with no window class of the official app is no handler: the row uses the kitty path.
    fs::remove_file(at(home, "data/applications/opencode-dev.desktop")).unwrap();
    desktop_file("other-app", "other.app");
    assert_eq!(row(Some(both_programs())), json!([true, "absent", true]));
    assert_eq!(row(None), json!([false, "absent", "absent"]));
    invalidate_open_code_rune();
}

#[test]
fn the_registered_opencode_source_loads_from_its_fixed_folder_and_stays_off_when_disabled() {
    let home = TempDir::new().unwrap();
    let home = home.path().to_str().unwrap();
    let sources = default_sources(home);
    let data_dir = at(home, ".local/share/opencode");
    let calls = Calls::default();
    let (seen, thread) =
        (calls.clone(), open_code_thread("ses_one", json!({ "nativeUnread": true, "readStatus": "unread" })));
    let reader = FakeReader::new(move |source, _| {
        seen.add(format!("{} {}", source.data_dir, source.cache_scope));
        Ok(loaded(threads_of(&json!([thread]))))
    });
    let loader = Loader::new(Readers { opencode: reader, ..no_readers() }, no_tools(home));
    let scan = |sources: &[AppSource]| run(load(&loader, sources, NOW));
    assert_eq!(status_of(&scan(&sources), "opencode"), "missing");
    assert_eq!(calls.take(), [""; 0]);
    fs::create_dir_all(&data_dir).unwrap();
    let board = scan(&sources);
    assert_eq!(calls.take(), [format!("{data_dir} {data_dir}")]);
    assert_eq!(status_of(&board, "opencode"), "ready");
    let names = ["id", "externalId", "sourceId", "sourceLabel", "canOpen", "nativeUnread"];
    assert_eq!(fields(&board.threads[0], &names), json!(["ses_one", "ses_one", "opencode", "OpenCode", false, true]));
    let disabled: Vec<AppSource> = sources
        .iter()
        .map(|source| {
            let fields: Value = serde_json::from_str(&js::stringify_lossless(&source.to_json())).unwrap();
            AppSource::from_fields(&with(&fields, json!({ "enabled": source.id() != "opencode" })))
        })
        .collect();
    let board = scan(&disabled);
    assert_eq!((status_of(&board, "opencode"), board.threads.len()), ("disabled", 0));
    assert_eq!(calls.take(), [""; 0]);
}

/// A made-up `/proc` with a kitty (200), a shell (300), and OpenCode TUIs.
#[cfg(unix)]
struct Terminals {
    folder: TempDir,
    calls: Calls,
}

#[cfg(unix)]
impl Terminals {
    fn new() -> Self {
        let terminals = Self { folder: TempDir::new().unwrap(), calls: Calls::default() };
        terminals.add(200, "kitty", 1, &[], None);
        terminals.add(300, "bash", 200, &[], None);
        terminals.add(400, "opencode", 300, &["/usr/bin/opencode", "--session", "ses_terminal"], Some("/work/folder"));
        terminals
    }

    fn path(&self) -> &str {
        self.folder.path().to_str().unwrap()
    }

    fn add(&self, pid: u32, name: &str, parent: u32, args: &[&str], cwd: Option<&str>) {
        let file = |name: &str| at(self.path(), &format!("{pid}/{name}"));
        write(&file("stat"), format!("{pid} ({name}) S {parent} 1 1 0 -1 0 0 0 0 0 0 0 0 20 0 1 0 4377321 0\n"));
        write(&file("cmdline"), args.iter().map(|arg| format!("{arg}\0")).collect::<String>());
        let env = if cwd.is_some() { "KITTY_WINDOW_ID=7\0KITTY_LISTEN_ON=unix:@kitty-200\0" } else { "" };
        write(&file("environ"), env);
        if let Some(cwd) = cwd {
            std::os::unix::fs::symlink(cwd, file("cwd")).unwrap();
        }
    }

    fn loader(&self, platform: Platform, has_kitty: bool) -> (Loader, Arc<Mutex<Value>>) {
        let threads = Arc::new(Mutex::new(json!([])));
        let (listed, calls) = (threads.clone(), self.calls.clone());
        let reader = FakeReader::new(move |_, _| Ok(loaded(threads_of(&listed.lock().unwrap()))));
        let kitty = move |args: &[&str]| {
            calls.add(args.join(" "));
            let windows = json!([{ "id": 7, "title": "OC | Titled session" }]);
            let reply = json!([{ "tabs": [{ "windows": windows }] }]).to_string();
            if has_kitty { Ok(reply) } else { Err(RunError::default()) }
        };
        let tools = LoadTools {
            platform,
            proc_dir: self.path().to_owned(),
            kitty: Arc::new(kitty),
            find_rune: Arc::new(|| Some("opencode-rune")),
            find_programs: Arc::new(|| Ok(Some(both_programs()))),
            ..no_tools(self.path())
        };
        (Loader::new(Readers { opencode: reader, ..no_readers() }, tools), threads)
    }
}

#[cfg(unix)]
#[test]
fn a_local_opencode_row_gets_in_terminal_from_a_live_tui_on_linux_only() {
    let terminals = Terminals::new();
    let sources = [source("opencode", terminals.path())];
    let (loader, threads) = terminals.loader(Platform::Linux, true);
    let scan = |new: Value, after: i64| {
        *threads.lock().unwrap() = new;
        run(load(&loader, &sources, NOW + after))
    };
    let in_terminal = |board: &Board| {
        let rows = board.threads.iter().filter(|row| row.flag(key::IN_TERMINAL));
        let mut ids: Vec<_> = rows.map(|row| row.text(key::ID).to_owned()).collect();
        ids.sort_unstable();
        ids
    };
    let by_id = scan(
        json!([
            open_code_thread("ses_terminal", json!({})),
            open_code_thread("ses_desktop", json!({ "cwd": "/work/elsewhere" }))
        ]),
        0,
    );
    let names = ["inTerminal", "surface", "canOpen", "opensInKitty", "providerLabel"];
    assert_eq!(fields(find(&by_id, "ses_terminal"), &names), json!([true, "app", true, true, "OpenCode"]));
    assert_eq!(fields(find(&by_id, "ses_desktop"), &names[..1]), json!(["absent"]));
    // A TUI with no session argument keeps its kitty window: its one `ls` in each scan gives the folder and the title.
    assert_eq!(terminals.calls.take(), [""; 0]);
    let cwd = terminals.path();
    terminals.add(401, "opencode", 300, &["/usr/bin/opencode"], Some(cwd));
    let titled = |id: &str, cwd: &str| open_code_thread(id, json!({ "title": "Titled session", "cwd": cwd }));
    // A title match needs exactly one local, not archived thread with that folder and title; two give none.
    let board =
        scan(json!([titled("ses_one", cwd), titled("ses_two", cwd), titled("ses_three", "/work/other")]), 10_000);
    assert_eq!(in_terminal(&board), [""; 0]);
    assert_eq!(terminals.calls.take(), ["@ --to unix:@kitty-200 ls"]);
    let another = open_code_thread("ses_two", json!({ "title": "Another session" }));
    assert_eq!(in_terminal(&scan(json!([titled("ses_one", cwd), another]), 20_000)), ["ses_one"]);
    let sub = at(cwd, "sub");
    let same = scan(json!([titled("ses_one", cwd), titled("ses_other", &sub)]), 20_000);
    assert_eq!(in_terminal(&same), ["ses_one"]);
    assert!(find(&same, "ses_other").flag(key::OPEN_CHOICE));
    let ambiguous = scan(json!([titled("ses_one", "/work/elsewhere"), titled("ses_other", &sub)]), 20_000);
    assert_eq!(in_terminal(&ambiguous), [""; 0]);
    let matched = scan(json!([titled("ses_other", &sub)]), 20_000);
    let names = ["inTerminal", "opensInKitty", "openChoice"];
    assert_eq!(fields(&matched.threads[0], &names), json!([true, true, "absent"]));
    assert_eq!(matched.threads[0].hidden.terminal_pid, asb_core::thread::Field::Value(401));
    // One scan for 5 s; the next load after that scans again.
    terminals.calls.take();
    let one = || json!([open_code_thread("ses_terminal", json!({}))]);
    scan(one(), 24_000);
    assert_eq!(terminals.calls.take().len(), 0);
    scan(one(), 26_000);
    assert_eq!(terminals.calls.take().len(), 1);
    // Another system does not scan, and a kitty error skips that socket: the session ID still marks, the title match does not.
    for (platform, has_kitty, wanted) in [(Platform::MacOs, true, &[][..]), (Platform::Linux, false, &["ses_terminal"])]
    {
        let (loader, threads) = terminals.loader(platform, has_kitty);
        *threads.lock().unwrap() = json!([open_code_thread("ses_terminal", json!({})), titled("ses_title", cwd)]);
        assert_eq!(in_terminal(&run(load(&loader, &sources, NOW))), wanted);
    }
}

#[test]
fn the_registered_claude_source_lists_claude_code_cli_sessions_when_its_app_folder_does_not_exist() {
    let home = Home::new(&[]);
    let sources = default_sources(&home.at(""));
    let sources: Vec<AppSource> = sources.into_iter().filter(|source| source.id() == "claude-desktop-code").collect();
    let app_dir = match Platform::CURRENT {
        Platform::Linux => home.at(".config/Claude"),
        Platform::MacOs => home.at("Library/Application Support/Claude"),
        Platform::Windows => home.at("AppData/Roaming/Claude"),
    };
    assert_eq!(sources[0].data_dir(), app_dir);
    assert_eq!(sources[0].projects_dir(), home.at(".claude/projects"));
    let session_id = "cccccccc-dddd-4eee-8fff-000000000000";
    let transcript = format!(".claude/projects/synthetic-project/{session_id}.jsonl");
    let record = |kind: &str, ago: i64, message: Value| {
        json!({
            "type": kind, "timestamp": iso(NOW - ago), "sessionId": session_id, "cwd": "/work/cli", "entrypoint": "cli",
            "message": message,
        })
    };
    let answer = json!({ "content": [{ "type": "text", "text": "Done." }], "stop_reason": "end_turn" });
    let task = json!({ "role": "user", "content": "Synthetic task" });
    home.append(&transcript, &[record("user", 60_000, task), record("assistant", 30_000, answer)]);
    // Both the file time and the last turn must be in the 7-day window of the CLI reader.
    set_file_time(&home.at(&transcript), NOW);
    let scan = || run(load(&home.loader, &sources, NOW));
    let board = scan();
    assert_eq!((board.providers[0].status, &*board.providers[0].message), ("ready", ""));
    let names = ["surface", "providerLabel", "externalId", "sourceId"];
    assert_eq!(fields(&board.threads[0], &names), json!(["cli", "Claude Code CLI", session_id, "claude-desktop-code"]));
    fs::remove_dir_all(home.at(".claude/projects/synthetic-project")).unwrap();
    let missing = scan();
    assert_eq!((statuses(&missing), missing.threads.len()), (vec![("claude-desktop-code", "missing")], 0));
    write(&app_dir, "synthetic");
    assert_eq!(statuses(&scan()), [("claude-desktop-code", "error")]);
}

#[test]
fn one_claude_cli_row_stays_per_session_when_two_sources_list_it() {
    let cli = |id: &str, external_id: &str, no_transcript: bool| {
        json!({
            "id": id, "externalId": external_id, "provider": "claude-desktop-code", "source": "claude-cli", "surface": "cli",
            "title": id, "updatedAtMs": NOW - 1000, "cliNoTranscript": no_transcript,
        })
    };
    let threads = json!([
        cli("first:cli:s1", "s1", true),
        cli("second:cli:s1", "s1", false),
        cli("first:cli:s2", "s2", false),
        cli("second:cli:s2", "s2", false),
        cli("first:cli:s3", "s3", true),
        cli("second:cli:s3", "s3", true),
    ]);
    let home = TempDir::new().unwrap();
    let home = home.path().to_str().unwrap();
    let loader = Loader::new(Readers { claude: FakeReader::of(&threads), ..no_readers() }, no_tools(home));
    let board = run(load(&loader, &[source("claude-desktop-code", home)], NOW));
    let mut rows: Vec<_> = board.threads.iter().map(|row| (row.text(key::ID), row.hidden.shared_cli)).collect();
    rows.sort_unstable();
    // Only the session with exactly one transcript has a known origin.
    assert_eq!(rows, [("first:cli:s2", true), ("first:cli:s3", true), ("second:cli:s1", false)]);
}

#[test]
fn pi_rows_have_their_label_chat_flag_hidden_session_file_and_usage_title() {
    const PI_ID: &str = "0f1e2d3c-4b5a-4697-8877-665544332211";
    let home = TempDir::new().unwrap();
    let home = home.path().to_str().unwrap();
    let file = at(home, &format!("--w--/1_{PI_ID}.jsonl"));
    let start = json!({ "type": "session", "version": 3, "id": PI_ID, "timestamp": iso(NOW - HOUR), "cwd": home });
    write(&file, jsonl(&[start, json!({ "type": "session_info", "name": "Pi work" })]));
    set_file_time(&file, NOW - 60_000);
    let env = Env::from_iter([("XDG_STATE_HOME".to_owned(), at(home, "state"))]);
    let pi = Arc::new(PiReader::new(&env, home, Platform::CURRENT));
    let loader = Loader::new(Readers { pi, ..no_readers() }, no_tools(home));
    let board = run(load(&loader, &[source("pi", home)], NOW));
    let row = &board.threads[0];
    let names = ["id", "providerLabel", "title", "chat", "state", "piStatus"];
    assert_eq!(fields(row, &names), json!([format!("pi:{PI_ID}"), "Pi", "Pi work", true, "unknown", "absent"]));
    assert_eq!(row.hidden.pi_session_file.as_deref(), Some(&*file));
    assert!(!board.to_json().contains(&js::stringify(&json!(file))));
    assert_eq!(board.session_titles().title_of("pi", PI_ID), "Pi work");
    let remote = json!({ "id": "pi:x", "externalId": PI_ID, "provider": "pi", "remote": true, "@piSessionFile": file });
    assert_eq!(fields(&super::row(&remote, NOW), &["chat"]), json!(["absent"]));
}

/// "app open choice and OpenCode windows survive a scan, and one lookup finds the programs".
#[test]
fn the_programs_are_looked_up_once_for_each_engine_also_when_the_lookup_fails() {
    let home = TempDir::new().unwrap();
    let home = home.path().to_str().unwrap();
    for fails in [false, true] {
        let lookups = Arc::new(AtomicUsize::new(0));
        let seen = lookups.clone();
        let find_programs = move || {
            seen.fetch_add(1, Ordering::Relaxed);
            if fails { Err(std::io::Error::other("no PATH")) } else { Ok(Some(both_programs())) }
        };
        let tools = LoadTools { find_programs: Arc::new(find_programs), ..no_tools(home) };
        let loader = Loader::new(no_readers(), tools);
        let machine = no_machine();
        for _ in 0..2 {
            let input =
                LoadInput { sources: &[], machine: &machine, codex_watch: None, other_watch: None, now_ms: NOW };
            assert_eq!(run(loader.load(input, OpenApprovals::default)).is_err(), fails);
        }
        assert_eq!(lookups.load(Ordering::Relaxed), 1);
    }
}

/// "session messages use the scoped row IDs of a non-builtin source"
#[test]
fn session_messages_use_the_scoped_row_ids_of_a_non_builtin_source() {
    let home = TempDir::new().unwrap();
    let home = home.path().to_str().unwrap();
    let mut sources = default_sources(home);
    let work = json!({ "id": "work", "label": "Work", "builtin": false, "launcher": "/bin/true", "dataDir": at(home, "work") });
    sources.push(AppSource::from_fields(&with(&source("codex", home).to_json().to_value(), work)));
    let work_dir = at(home, "work");
    let codex = FakeReader::new(move |source, _| {
        let messages = json!([{ "from": LOCAL_ID, "atMs": NOW - 2000 }]);
        let thread = json!([{ "id": ID, "externalId": ID, "provider": "codex", "source": "vscode", "incomingMessages": messages }]);
        Ok(loaded(if source.data_dir == work_dir { threads_of(&thread) } else { Threads::new() }))
    });
    let claude = FakeReader::of(&json!([{ "id": format!("claude-desktop-code:{LOCAL_ID}"), "externalId": LOCAL_ID,
        "provider": "claude-desktop-code", "source": "claude-desktop-code", "incomingMessages": [{ "from": ID, "atMs": NOW - 1000 }] }]));
    let loader = Loader::new(Readers { codex, claude, ..no_readers() }, no_tools(home));
    let board = js::parse(&run(load(&loader, &sources, NOW)).to_json()).unwrap();
    let (local, work) = (format!("claude-desktop-code:{LOCAL_ID}"), format!("work:{ID}"));
    let wanted =
        json!([{ "from": local, "to": work, "atMs": NOW - 2000 }, { "from": work, "to": local, "atMs": NOW - 1000 }]);
    assert_eq!(board["messages"], wanted);
}
