//! `switchboard-refresh.test.mjs`: when the board of an engine without a service scans, and the events of a service.

use asb_core::activity::messages::Machine;
use asb_core::claude::remote::ClaudeSources;
use asb_core::sources::AppSource;
use asb_engine::board::{BuildOptions, RowState, build_switchboard_dashboard};
use asb_engine::watch_paths::{WatchOptions, source_watch_paths};

use super::world::{Engine, LoadResult, World, norm, ready, timers_of, watched};
use super::*;
use crate::part_rows::thread;

const HOUR: i64 = 3_600_000;
const CODEX: &str = "/w/.codex";
const DESKTOP: &str = "/w/app/claude-code-sessions";
const CACHE: &str = "/w/app/Cache/Cache_Data";
const PROJECTS: &str = "/w/.claude/projects";
const REGISTRY: &str = "/w/.claude/sessions";

/// `switchboardWatchPaths` of the home `/w`.
fn paths() -> Vec<WatchedPath> {
    let projects = norm(PROJECTS);
    let source = |id: &str, folder: &str| {
        AppSource::from_fields(&json!({ "id": id, "provider": id, "label": id, "enabled": true, "builtin": true,
            "dataDir": norm(folder), "projectsDir": projects }))
    };
    let sources = [
        source("codex", CODEX),
        source("claude-desktop-code", "/w/app"),
        source("opencode", "/w/.local/share/opencode"),
        source("antigravity", "/w/.local/state/asb/agy"),
        source("pi", "/w/.pi/agent/sessions"),
        source("mcode", "/w/.minimax"),
    ];
    let (env, remote, home) = (Env::new(), ClaudeSources::default().remote, norm("/w"));
    let options = WatchOptions { config_path: "", home: &home, env: &env, platform: Platform::Linux, remote: &remote };
    source_watch_paths(&sources, &options).into_iter().map(WatchedPath::from).collect()
}

/// The folders of all paths, with the watches of the system or without one for a folder with all folders below it.
fn world(is_native: bool) -> World {
    let world = World { is_native, ..World::default() };
    paths().iter().for_each(|path| world.make(&path.path));
    world
}

/// `load` gets the number of the scan and the time.
async fn engine_with(
    world: World,
    platform: Platform,
    load: impl Fn(u32, i64) -> LocalFuture<LoadResult> + 'static,
) -> Engine {
    let loads = Cell::new(0);
    let load = move |now_ms, _| {
        loads.set(loads.get() + 1);
        load(loads.get(), now_ms)
    };
    let options = |options: &mut SnapshotOptions| {
        options.platform = platform;
        options.debounce_ms = 250.0;
    };
    Engine::new(world, paths(), load, options).start().await
}

async fn engine(load: impl Fn(u32, i64) -> LoadResult + 'static) -> Engine {
    engine_with(world(false), Platform::Linux, move |loads, now_ms| ready(load(loads, now_ms))).await
}

/// A board whose one row works.
fn working(now_ms: i64) -> Board {
    let row = json!({ "id": "one", "state": "working", "nativeUnread": null });
    board_of(&json!({ "threads": [row], "refreshIntervalMs": 2_000 }), now_ms)
}

/// `buildSwitchboardDashboard(threads, [], now)`
fn built(threads: &[Value], now_ms: i64) -> Board {
    let machine = Machine { machine_id: String::new(), name: "Made-up".to_owned() };
    let options = BuildOptions {
        now_ms: now_ms as f64,
        machine: &machine,
        has_open_code_programs: false,
        rune_scheme: None,
        next_step: &|_| None,
    };
    let threads = threads.iter().map(|fields| Arc::new(thread(fields))).collect();
    build_switchboard_dashboard(&threads, vec![], &options, &mut RowState::default())
}

#[test]
fn adaptive_clock_uses_every_unarchived_root_and_expires_working_without_file_events() {
    run(async {
        let mut rows = vec![
            json!({ "id": "pending", "provider": "codex", "lifecycleRunning": false, "nativeUnread": true }),
            json!({ "id": "waiting", "provider": "codex", "awaitingPermission": true }),
            json!({ "id": "archive", "provider": "codex", "archived": true, "lifecycleRunning": true, "agentActivityAtMs": NOW }),
            json!({ "id": "child", "provider": "codex", "isSubagent": true, "lifecycleRunning": true, "agentActivityAtMs": NOW }),
        ];
        assert_eq!(built(&rows, NOW).refresh_interval_ms, 5_000);
        rows.push(json!({ "id": "hidden-by-filter", "provider": "codex", "lifecycleRunning": true,
            "agentActivityAtMs": NOW - 6 * HOUR + 1_000 }));
        let board = built(&rows, NOW);
        assert_eq!(board.refresh_interval_ms, 2_000);
        assert!(!board.to_json().contains("nextStatusCheckAtMs"));
        let engine = engine(move |_, now_ms| Ok(built(&rows, now_ms))).await;
        engine.load().await;
        engine.time(1_001).await;
        assert_eq!(engine.load().await.borrow().refresh_interval_ms, 5_000);
        assert_eq!(engine.loads(), 2);
    });
}

#[test]
fn healthy_watchers_reuse_clean_active_scans_and_reconcile_missed_events_at_five_seconds() {
    run(async {
        let engine = engine(|_, now_ms| Ok(working(now_ms))).await;
        for (wait_ms, loads) in [(0, 1), (2_000, 1), (2_999, 1), (1, 2)] {
            engine.time(wait_ms).await;
            engine.load().await;
            assert_eq!(engine.loads(), loads);
        }
        // A Claude registry record write makes the next scan reload, so live waiting state is current.
        let paths = paths();
        let registry = paths.iter().find(|path| path.path == norm(REGISTRY)).unwrap();
        assert_eq!((registry.source, registry.recursive, registry.optional), (Some("claude"), false, true));
        let events =
            [("123.json", false), ("0.json", false), ("123.json.tmp", false), ("123.key", false), ("tmp", true)];
        assert_eq!(
            events.map(|(name, is_rename)| (registry.accepts)(name, is_rename)),
            [true, false, false, false, true]
        );
        engine.world.change(REGISTRY, "123.json");
        engine.time(2_000).await;
        engine.load().await;
        assert_eq!(engine.loads(), 3);
        assert_eq!(engine.hints.take(), [format!("claude {} false", norm(&format!("{REGISTRY}/123.json")))]);
    });
}

#[test]
fn a_missing_optional_remote_cache_preserves_local_watch_coverage_and_retries_discovery() {
    run(async {
        let world = world(false);
        world.remove(CACHE);
        let load = |_, now_ms| ready(Ok(working(now_ms)));
        let engine = engine_with(world, Platform::Linux, load).await;
        assert_eq!(engine.retry(), Some(60_000));
        engine.load().await;
        engine.time(2_000).await;
        engine.load().await;
        assert_eq!(engine.loads(), 1);
        engine.world.make(CACHE);
        engine.time(58_000).await;
        assert!(engine.world.open().contains(&norm(CACHE)));
        engine.load().await;
        assert_eq!((engine.loads(), engine.retry()), (2, None));
    });
}

#[test]
fn a_pc_without_the_claude_app_folder_keeps_full_watch_coverage_and_watches_the_desktop_store_when_it_appears() {
    run(async {
        let engine = engine(|_, now_ms| Ok(working(now_ms))).await;
        engine.world.remove("/w/app");
        engine.world.rename(DESKTOP, "claude-code-sessions");
        // The root event makes the load dirty, and a dirty load reconciles first.
        engine.load().await;
        assert!(!engine.world.open().contains(&norm(DESKTOP)));
        assert_eq!(engine.retry(), Some(60_000));
        engine.world.make(DESKTOP);
        engine.time(60_000).await;
        assert!(engine.world.open().contains(&norm(DESKTOP)));
    });
}

#[test]
fn source_bursts_coalesce_cap_busy_scans_and_emit_only_metadata() {
    run(async {
        let engine = engine(|loads, now_ms| {
            let row =
                json!({ "id": "one", "state": "working", "nativeUnread": null, "title": format!("Made-up {loads}") });
            Ok(board_of(&json!({ "threads": [row], "refreshIntervalMs": 2_000 }), now_ms))
        });
        let engine = engine.await;
        engine.load().await;
        let clients = Clients::new(&engine.snapshot, json!({})).await;
        let client = clients.connect().await;
        client.take(&engine.snapshot).await;
        for name in ["auth.json", "notifications.json", "pending.json", "state_9.sqlite-shm"] {
            engine.world.change(CODEX, name);
        }
        engine.time(250).await;
        assert_eq!(client.take(&engine.snapshot).await, [""; 0]);
        (0..151).for_each(|_| engine.world.change(CODEX, "state_9.sqlite-wal"));
        engine.time(1_749).await;
        engine.load().await;
        assert_eq!(engine.loads(), 1);
        engine.time(1).await;
        assert_eq!(engine.loads(), 2);
        assert_eq!(client.take(&engine.snapshot).await, ["dashboard\ndata: {\"reason\":\"file-change\"}"]);
        assert_eq!(engine.hints.take(), [format!("codex {} false", norm(&format!("{CODEX}/state_9.sqlite-wal")))]);
    });
}

#[test]
fn idle_source_changes_wake_after_debounce_and_preserve_one_follow_up_during_a_scan() {
    run(async {
        let (release, gate) = oneshot::channel::<()>();
        let gate = Cell::new(Some(gate));
        let load = move |loads: u32, now_ms| -> LocalFuture<LoadResult> {
            let gate = (loads == 2).then(|| gate.take()).flatten();
            Box::pin(async move {
                if let Some(gate) = gate {
                    let _ = gate.await;
                }
                let state = if loads == 2 { "working" } else { "idle" };
                let mut threads = vec![json!({ "id": "one", "state": "idle", "nativeUnread": null })];
                threads
                    .extend((loads > 1).then(|| json!({ "id": "new-session", "state": state, "nativeUnread": null })));
                let interval = if loads == 2 { 2_000 } else { 5_000 };
                Ok(board_of(&json!({ "threads": threads, "refreshIntervalMs": interval }), now_ms))
            })
        };
        let engine = engine_with(world(false), Platform::Linux, load).await;
        assert_eq!(engine.load().await.borrow().refresh_interval_ms, 5_000);
        let clients = Clients::new(&engine.snapshot, json!({})).await;
        let _client = clients.connect().await;
        engine.world.change(CODEX, "session_index.jsonl");
        engine.time(249).await;
        assert_eq!(engine.loads(), 1);
        engine.time(1).await;
        assert_eq!(engine.loads(), 2);
        (0..50).for_each(|_| engine.world.change(CODEX, ".codex-global-state.json"));
        engine.time(250).await;
        assert_eq!(engine.loads(), 2);
        release.send(()).unwrap();
        settle().await;
        let board = engine.load().await;
        assert_eq!(board.borrow().refresh_interval_ms, 2_000);
        assert_eq!(board.borrow().threads[1].text(key::STATE), "working");
        engine.time(1_749).await;
        assert_eq!(engine.loads(), 2);
        engine.time(1).await;
        assert_eq!((engine.loads(), engine.hints.take().len()), (3, 2));
        engine.time(250).await;
        assert_eq!(engine.loads(), 3);
    });
}

#[test]
fn watch_failures_use_active_fallback_retry_missing_stores_and_follow_atomic_directory_replacement() {
    run(async {
        let world = world(false);
        world.has_watch_fault.set(true);
        let engine = engine_with(world, Platform::Linux, |_, now_ms| ready(Ok(working(now_ms)))).await;
        let world = &engine.world;
        for (wait_ms, loads) in [(0, 1), (1_999, 1), (1, 2)] {
            engine.time(wait_ms).await;
            engine.load().await;
            assert_eq!(engine.loads(), loads);
        }
        world.has_watch_fault.set(false);
        engine.time(3_000).await;
        assert_eq!(world.open().len(), paths().len());
        let old = world.on_event(CODEX);
        world.remove(CODEX);
        paths().iter().for_each(|path| world.make(&path.path));
        // A moved or removed watch root reports its own name, as inotify does.
        old(WatchEvent::Rename(Some(".codex".to_owned())));
        engine.load().await;
        let watches = |path: &str| -> Vec<bool> {
            let path = norm(path);
            let watches = world.watches.borrow();
            watches.iter().filter(|watch| watch.path == path).map(|watch| watch.is_open.get()).collect()
        };
        assert_eq!(watches(CODEX), [false, true]);
        world.remove(PROJECTS);
        world.rename(PROJECTS, "projects");
        // Busy scans start at most once per 2 s.
        engine.time(2_000).await;
        engine.load().await;
        assert_eq!(watches(PROJECTS), [false]);
        world.make(PROJECTS);
        engine.time(5_000).await;
        assert_eq!(watches(PROJECTS), [false, true]);
    });
}

#[test]
fn unsupported_recursive_watch_covers_new_child_directories_and_closes_every_owned_resource() {
    run(async {
        let load = |_, now_ms| ready(Ok(working(now_ms)));
        let engine = engine_with(world(false), Platform::MacOs, load).await;
        engine.load().await;
        let clients = Clients::new(&engine.snapshot, json!({})).await;
        let client = clients.connect().await;
        client.take(&engine.snapshot).await;
        engine.world.make("/w/.codex/sessions/2026/10");
        engine.world.rename("/w/.codex/sessions", "2026");
        engine.time(2_000).await;
        assert!(engine.world.open().contains(&norm("/w/.codex/sessions/2026/10")));
        engine.world.change(CODEX, "state_9.sqlite-wal");
        assert_ne!(timers_of(&engine.snapshot), [None; 4]);
        engine.snapshot.close();
        assert_eq!(engine.world.open(), [""; 0]);
        assert_eq!((timers_of(&engine.snapshot), engine.snapshot.activity().clients), ([None; 4], 0));
        until("end of the stream", || !client.events.borrow().is_empty()).await;
        assert_eq!(client.events.take(), ["end"]);
    });
}

/// A test of `app-sources.test.mjs`.
#[test]
fn dynamic_source_paths_retain_recursive_fallback_and_discover_new_directories_on_the_existing_retry_clock() {
    run(async {
        let (root, child) = ("/w/.codex/sessions", "/w/.codex/sessions/new/nested");
        // The other stores are missing, so the retry timer runs.
        let world = World::default();
        world.make(root);
        let load = |now_ms, _| ready(Ok(board_of(&json!({}), now_ms)));
        let engine = Engine::new(world, paths(), load, |options| {
            options.platform = Platform::MacOs;
            options.debounce_ms = 250.0;
        });
        engine.snapshot.start();
        settle().await;
        let recursive_tries = || -> Vec<String> {
            let log = engine.world.log.borrow();
            log.iter().filter(|line| line.starts_with("watch ") && line.ends_with(" true")).cloned().collect()
        };
        assert_eq!(recursive_tries(), [format!("watch {} true", norm(root))]);
        engine.world.make(child);
        engine.world.rename(root, "new");
        assert_eq!(timers_of(&engine.snapshot), [Some(250), Some(5_000), None, None]);
        engine.time(4_999).await;
        assert!(!engine.world.open().contains(&norm(child)));
        engine.time(1).await;
        assert!(engine.world.open().contains(&norm(child)));
        assert_eq!(recursive_tries().len(), 1);
        assert_eq!((engine.loads(), timers_of(&engine.snapshot)), (0, [None, Some(5_000), None, None]));
    });
}

#[test]
fn linux_watches_each_directory_once_never_recursively_and_still_sees_nested_files_and_new_folders() {
    run(async {
        let load = |_, now_ms| ready(Ok(working(now_ms)));
        let is_recursive = |engine: &Engine| -> Vec<bool> {
            engine.world.watches.borrow().iter().map(|watch| watch.recursive).collect()
        };
        let native = engine_with(world(true), Platform::MacOs, load).await;
        assert_eq!(is_recursive(&native), paths().iter().map(|path| path.recursive).collect::<Vec<_>>());
        let engine = engine_with(world(true), Platform::Linux, load).await;
        let (root, year) = ("/w/.codex/sessions", "/w/.codex/sessions/2026");
        let month = "/w/.codex/sessions/2026/10";
        engine.world.make(month);
        engine.world.rename(root, "2026");
        engine.load().await;
        let mut open: Vec<String> = paths().into_iter().map(|path| path.path).collect();
        open.extend([year, month].map(norm));
        open.sort();
        assert_eq!(engine.world.open(), open);
        assert!(!is_recursive(&engine).contains(&true));
        engine.time(2_000).await;
        engine.load().await;
        let loads = engine.loads();
        engine.world.change(month, "rollout-a.jsonl");
        engine.load().await;
        assert_eq!(engine.loads(), loads + 1);
        assert_eq!(
            engine.hints.take(),
            [
                format!("codex {} true", norm(year)),
                format!("codex {} false", norm(&format!("{month}/rollout-a.jsonl")))
            ]
        );
    });
}

#[test]
fn watcher_errors_and_failed_scans_retry_without_a_tight_loop() {
    run(async {
        let has_fault = Rc::<Cell<bool>>::default();
        let fault = has_fault.clone();
        let engine = engine(move |_, now_ms| {
            let threads = json!([{ "id": "one", "state": "idle", "nativeUnread": null }]);
            let board = board_of(&json!({ "threads": threads }), now_ms);
            if fault.get() { Err(LoadError::new("Local source unavailable")) } else { Ok(board) }
        });
        let engine = engine.await;
        engine.load().await;
        let clients = Clients::new(&engine.snapshot, json!({})).await;
        let _client = clients.connect().await;
        engine.world.on_event(CODEX)(WatchEvent::Failed);
        assert!(!engine.world.open().contains(&norm(CODEX)));
        has_fault.set(true);
        engine.time(250).await;
        assert_eq!(engine.loads(), 2);
        (0..100).for_each(|_| engine.world.change(CODEX, "state_9.sqlite-wal"));
        engine.time(4_999).await;
        engine.load().await;
        assert_eq!(engine.loads(), 2);
        has_fault.set(false);
        engine.time(1).await;
        assert_eq!(engine.loads(), 3);
    });
}

/// A service with one watched folder and one reader of the events.
async fn service(load: impl Fn(i64) -> Board + 'static) -> (Engine, Clients, Client) {
    let world = World::default();
    world.make(CODEX);
    let options = |options: &mut SnapshotOptions| {
        options.is_service = true;
        options.debounce_ms = 250.0;
    };
    let engine = Engine::new(world, vec![watched(CODEX, "codex")], move |now_ms, _| ready(Ok(load(now_ms))), options);
    let clients = Clients::new(&engine.snapshot, json!({})).await;
    let client = clients.connect().await;
    let engine = engine.start().await;
    assert_eq!(engine.loads(), 1);
    (engine, clients, client)
}

/// The `dashboard` events since the last call.
async fn events(engine: &Engine, client: &Client) -> usize {
    client.take(&engine.snapshot).await.iter().filter(|event| event.starts_with("dashboard\n")).count()
}

#[test]
fn a_scan_sends_the_dashboard_event_only_when_the_list_changed_also_a_timer_scan() {
    run(async {
        let title = Rc::new(Cell::new("A"));
        let expiry_ms = Rc::new(Cell::new(f64::INFINITY));
        let (shown, expiry) = (title.clone(), expiry_ms.clone());
        let load = move |now_ms| {
            let threads = json!([{ "id": "one", "state": "idle", "title": shown.get() }]);
            let mut board = board_of(&json!({ "threads": threads }), now_ms);
            board.hidden.next_status_check_at_ms = expiry.get();
            board
        };
        let (engine, _clients, client) = service(load).await;
        assert_eq!(events(&engine, &client).await, 1);
        // A file event scan that finds the same list: no event. A changed list: one event.
        for (new_title, count) in [("A", 0), ("B", 1)] {
            title.set(new_title);
            engine.world.change(CODEX, "state_9.sqlite-wal");
            engine.time(250).await;
            assert_eq!(events(&engine, &client).await, count);
        }
        assert_eq!(engine.loads(), 3);
        // A safety scan (5 min at rest) that finds the same list sends nothing; a timer scan that changed the list sends one event.
        engine.time(300_000).await;
        assert_eq!((engine.loads(), events(&engine, &client).await), (4, 0));
        expiry_ms.set((engine.clock.now() + 303_000) as f64);
        title.set("C");
        engine.time(300_000).await;
        assert_eq!((engine.loads(), events(&engine, &client).await), (5, 1));
        // The status expiry scan, 3 s later, changed the list: one event.
        title.set("D");
        engine.time(3_000).await;
        assert_eq!((engine.loads(), events(&engine, &client).await), (6, 1));
    });
}

#[test]
fn a_status_expiry_with_no_file_event_sends_one_dashboard_event_for_the_changed_state() {
    run(async {
        let activity = NOW - 6 * HOUR + 3_000;
        let rows = [json!({ "id": "one", "provider": "codex", "lifecycleRunning": true, "agentActivityAtMs": activity,
            "updatedAtMs": activity })];
        let (engine, _clients, client) = service(move |now_ms| built(&rows, now_ms)).await;
        let state = || engine.snapshot.cached().unwrap().borrow().threads[0].text(key::STATE).to_owned();
        assert_eq!((state(), events(&engine, &client).await), ("working".to_owned(), 1));
        engine.time(4_000).await;
        assert_eq!((state(), events(&engine, &client).await), ("unknown".to_owned(), 1));
        assert_eq!(engine.loads(), 2);
    });
}

#[test]
fn the_service_safety_scan_runs_every_5_minutes_at_rest_and_while_a_local_row_works() {
    run(async {
        let is_working = Rc::<Cell<bool>>::default();
        let works = is_working.clone();
        let load = move |now_ms| {
            let (state, interval) = if works.get() { ("working", 2_000) } else { ("idle", 5_000) };
            let list = json!({ "threads": [{ "id": "one", "state": state }], "refreshIntervalMs": interval });
            board_of(&list, now_ms)
        };
        let (engine, _clients, _client) = service(load).await;
        engine.time(299_999).await;
        assert_eq!(engine.loads(), 1);
        engine.time(1).await;
        assert_eq!(engine.loads(), 2);
        // A file event scan sees the work; the safety scan stays 5 minutes after the last full scan.
        is_working.set(true);
        engine.world.change(CODEX, "state_9.sqlite-wal");
        engine.time(250).await;
        assert_eq!(engine.loads(), 3);
        engine.time(299_749).await;
        assert_eq!(engine.loads(), 3);
        engine.time(1).await;
        assert_eq!(engine.loads(), 4);
    });
}
