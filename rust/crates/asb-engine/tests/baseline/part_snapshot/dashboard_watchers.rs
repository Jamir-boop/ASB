//! `dashboard-watchers.test.mjs`: the watched folders, and the scans of a service. `live_watch.rs` has the test with the watches of the system.

use asb_core::reader::FileChange;

use super::world::{Engine, LoadResult, World, norm, ready, timers_of, watched};
use super::*;

const ROOT: &str = "/w/sessions";

fn root() -> WatchedPath {
    WatchedPath { recursive: true, ..watched(ROOT, "codex") }
}

/// The made-up folders `sessions/a/b` and `sessions/c`.
fn folders() -> World {
    let world = World::default();
    ["/w/sessions/a/b", "/w/sessions/c"].iter().for_each(|folder| world.make(folder));
    world
}

/// A snapshot that is no service, with a list that never changes.
async fn engine(world: World, paths: Vec<WatchedPath>) -> Engine {
    Engine::new(world, paths, |now_ms, _| ready(Ok(board_of(&json!({}), now_ms))), |_| {}).start().await
}

#[test]
fn steady_state_dirty_loads_and_change_events_cause_no_stat_readdir_or_walk() {
    run(async {
        let engine = engine(folders(), vec![root()]).await;
        let world = &engine.world;
        assert_eq!(world.open(), [ROOT, "/w/sessions/a", "/w/sessions/a/b", "/w/sessions/c"].map(norm));
        assert!(world.watches.borrow().iter().all(|watch| !watch.recursive));
        for _ in 0..5 {
            world.change("/w/sessions/a/b", "rollout-a.jsonl");
            engine.load().await;
            engine.time(5_000).await;
        }
        assert_eq!(engine.loads(), 5);
        assert_eq!((world.looks(), world.watches.borrow().len()), ([0, 0], 4));
    });
}

#[test]
fn full_coverage_with_no_failures_arms_no_retry_timer_and_10_quiet_minutes_read_and_walk_nothing() {
    run(async {
        let engine = engine(folders(), vec![root()]).await;
        assert_eq!(timers_of(&engine.snapshot), [None; 4]);
        let reads = engine.path_reads.get();
        engine.time(600_000).await;
        assert_eq!((engine.path_reads.get() - reads, engine.world.looks()), (0, [0, 0]));
        assert_eq!(timers_of(&engine.snapshot), [None; 4]);
    });
}

#[test]
fn a_rename_event_for_a_new_directory_attaches_it_and_its_nested_directory_without_a_full_walk() {
    run(async {
        // The filter drops every rename event: structure work must not depend on it.
        let accepts = Rc::new(|_: &str, is_rename: bool| !is_rename);
        let engine = engine(folders(), vec![WatchedPath { accepts, ..root() }]).await;
        let world = &engine.world;
        world.make("/w/sessions/new/nested");
        world.rename(ROOT, "new");
        world.change(ROOT, "rollout-a.jsonl");
        engine.load().await;
        let nested = "/w/sessions/new/nested";
        let open = [ROOT, "/w/sessions/a", "/w/sessions/a/b", "/w/sessions/c", "/w/sessions/new", nested].map(norm);
        assert_eq!(world.open(), open);
        // One stat for the event entry, then one stat and one readdir for each new directory.
        assert_eq!(world.looks(), [3, 2]);
        world.make("/w/sessions/new/nested/deep");
        world.rename(nested, "deep");
        world.change(ROOT, "rollout-a.jsonl");
        engine.load().await;
        assert!(world.open().contains(&norm("/w/sessions/new/nested/deep")));
    });
}

#[test]
fn the_scan_that_follows_a_directory_creation_event_has_the_new_watcher_before_it_loads() {
    run(async {
        let engine = engine(folders(), vec![root()]).await;
        engine.world.make("/w/sessions/new");
        engine.world.rename(ROOT, "new");
        engine.load().await;
        let scans = engine.scans.borrow();
        assert_eq!(scans.len(), 1);
        assert!(scans[0].open.contains(&norm("/w/sessions/new")));
    });
}

#[test]
fn a_rename_event_for_a_removed_directory_closes_its_watcher_and_those_of_its_descendants() {
    run(async {
        let engine = engine(folders(), vec![root()]).await;
        engine.world.remove("/w/sessions/a");
        engine.world.rename(ROOT, "a");
        engine.load().await;
        assert_eq!(engine.world.open(), [ROOT, "/w/sessions/c"].map(norm));
        assert_eq!(engine.world.looks(), [1, 0]);
    });
}

#[test]
fn rename_events_for_plain_and_vanished_files_cost_one_stat_each_and_attach_nothing() {
    run(async {
        let engine = engine(folders(), vec![root()]).await;
        let world = &engine.world;
        world.rename("/w/sessions/c", "rollout-new.jsonl");
        engine.load().await;
        assert_eq!(world.looks(), [1, 0]);
        // An atomic save: the temporary name is gone and the final name is a file.
        world.rename("/w/sessions/c", "rollout-new.jsonl.tmp");
        world.rename("/w/sessions/c", "rollout-new.jsonl");
        engine.load().await;
        assert_eq!(world.looks(), [2, 0]);
        assert_eq!((world.watches.borrow().len(), world.open().len()), (4, 4));
    });
}

/// A relative `XDG_DATA_HOME` or `HOME` gives such a path.
#[test]
fn an_event_below_a_relative_watch_path_counts_and_has_the_resolved_path() {
    run(async {
        let world = World::default();
        world.make("data/codex/a");
        let engine = engine(world, vec![WatchedPath { recursive: true, ..watched("data/codex", "codex") }]).await;
        engine.load().await;
        let loads = engine.loads();
        engine.world.change("data/codex", "one.jsonl");
        engine.world.change("data/codex/a", "two.jsonl");
        engine.world.change("data/codex", "../outside");
        engine.load().await;
        assert_eq!(engine.loads(), loads + 1);
        let file = |name| asb_core::path::resolve_here(name).unwrap();
        let hints =
            ["data/codex/one.jsonl", "data/codex/a/two.jsonl"].map(|name| format!("codex {} false", file(name)));
        assert_eq!(*engine.hints.borrow(), hints);
    });
}

#[test]
fn a_large_structure_burst_falls_back_to_one_full_walk() {
    run(async {
        let engine = engine(folders(), vec![root()]).await;
        let world = &engine.world;
        world.make("/w/sessions/burst");
        (0..500).for_each(|index| {
            world.rename(ROOT, &if index == 0 { "burst".to_owned() } else { format!("file-{index}.tmp") });
        });
        engine.load().await;
        assert!(world.open().contains(&norm("/w/sessions/burst")));
        // The walk costs one stat and one readdir for each of the five directories, and nothing for the 500 entries.
        assert_eq!(world.looks(), [5, 5]);
    });
}

#[test]
fn the_300_s_safety_walk_runs_only_before_a_dirty_load_and_never_on_the_retry_timer() {
    run(async {
        let cache = WatchedPath { optional: true, ..watched("/w/cache", "claude") };
        let engine = engine(folders(), vec![root(), cache]).await;
        let world = &engine.world;
        world.make("/w/sessions/silent");
        engine.time(300_000).await;
        engine.time_of_retry().await;
        assert_eq!(world.looks(), [6, 0]);
        world.change(ROOT, "rollout-a.jsonl");
        engine.load().await;
        assert!(world.open().contains(&norm("/w/sessions/silent")));
        assert_eq!(world.looks(), [6, 5]);
        for (wait_ms, readdirs) in [(299_999, 0), (1, 5)] {
            engine.time(wait_ms).await;
            world.change(ROOT, "rollout-a.jsonl");
            engine.load().await;
            assert_eq!(world.looks()[1], readdirs);
        }
    });
}

#[test]
fn the_5_s_retry_checks_a_missing_required_root_without_walking_healthy_directories_and_recovers_its_events() {
    run(async {
        let late = WatchedPath { recursive: true, ..watched("/w/late", "claude") };
        let engine = engine(folders(), vec![root(), late]).await;
        let world = &engine.world;
        assert_eq!(engine.retry(), Some(5_000));
        engine.time_of_retry().await;
        engine.time_of_retry().await;
        assert_eq!(world.looks(), [2, 0]);
        assert_eq!((world.watches.borrow().len(), world.open().len()), (4, 4));
        world.make("/w/late/nested");
        engine.time_of_retry().await;
        assert_eq!((world.looks(), engine.retry()), ([2, 2], None));
        world.change("/w/late/nested", "local-synthetic.json");
        engine.load().await;
        assert_eq!(engine.hints.take(), [format!("claude {} false", norm("/w/late/nested/local-synthetic.json"))]);
        engine.time(600_000).await;
        assert_eq!(world.looks(), [0, 0]);
    });
}

#[test]
fn failed_watcher_trees_recover_independently_replaced_roots_discard_old_watches_and_source_removal_closes_its_tree() {
    run(async {
        let world = folders();
        world.make("/w/other/child");
        let other = WatchedPath { recursive: true, ..watched("/w/other", "claude") };
        let engine = engine(world, vec![root(), other]).await;
        let world = &engine.world;
        let healthy = [ROOT, "/w/sessions/a", "/w/sessions/a/b", "/w/sessions/c"].map(norm);
        let is_open = |path: &str| world.open().contains(&norm(path));
        world.on_event("/w/other/child")(WatchEvent::Failed);
        assert!(!is_open("/w/other/child"));
        engine.time_of_retry().await;
        assert_eq!(world.looks(), [2, 2]);
        assert_eq!(world.watches.borrow().iter().filter(|watch| healthy.contains(&watch.path)).count(), 4);
        engine.load().await;
        world.change("/w/other/child", "local-recovered.json");
        engine.load().await;
        assert_eq!(
            engine.hints.take().last().unwrap(),
            &format!("claude {} false", norm("/w/other/child/local-recovered.json"))
        );
        let replaced = world.on_event("/w/other");
        world.remove("/w/other");
        world.make("/w/other/new");
        replaced(WatchEvent::Rename(Some("other".to_owned())));
        engine.load().await;
        assert!(!is_open("/w/other/child") && is_open("/w/other/new"));
        assert_eq!(world.watches.borrow().iter().filter(|watch| watch.path == norm("/w/other")).count(), 2);
        world.change("/w/other/new", "local-replaced.json");
        engine.load().await;
        assert_eq!(
            engine.hints.take().last().unwrap(),
            &format!("claude {} false", norm("/w/other/new/local-replaced.json"))
        );
        let removed = ["/w/other", "/w/other/new"].map(|path| world.on_event(path));
        engine.paths.borrow_mut().pop();
        // The source registry is a watch root: its change makes the next load dirty.
        world.change(ROOT, "rollout-a.jsonl");
        engine.load().await;
        assert_eq!(world.open(), healthy);
        for event in [replaced].iter().chain(&removed) {
            event(WatchEvent::Rename(Some("new".to_owned())));
            event(WatchEvent::Failed);
        }
        assert_eq!((engine.retry(), world.open()), (None, healthy.to_vec()));
    });
}

#[test]
fn a_watch_path_registry_read_error_retries_every_5_s_until_a_read_works_also_after_a_dirty_load() {
    run(async {
        let engine = Engine::new(
            folders(),
            vec![root()],
            |now_ms, _| ready(Ok(board_of(&json!({}), now_ms))),
            // Later than the retry, so that only the load below reads the paths.
            |options| options.debounce_ms = 1e9,
        );
        engine.has_paths_fault.set(true);
        let engine = engine.start().await;
        let world = &engine.world;
        let recover = async || {
            assert_eq!(engine.retry(), Some(5_000));
            engine.time_of_retry().await;
            assert_eq!(engine.retry(), Some(5_000));
            engine.has_paths_fault.set(false);
            engine.time_of_retry().await;
            assert_eq!((engine.retry(), world.looks()), (None, [4, 4]));
        };
        recover().await;
        engine.has_paths_fault.set(true);
        world.change(ROOT, "rollout-a.jsonl");
        let error = engine.snapshot.load(false).await.unwrap_err();
        assert_eq!(error.message, "Source registry unavailable");
        recover().await;
        assert_eq!(world.watches.borrow().len(), 4);
    });
}

#[test]
fn a_watcher_error_and_a_watch_root_that_reports_its_own_name_each_cause_one_full_walk() {
    run(async {
        let engine = engine(folders(), vec![root()]).await;
        let world = &engine.world;
        world.on_event("/w/sessions/c")(WatchEvent::Failed);
        assert_eq!(engine.retry(), Some(5_000));
        engine.time_of_retry().await;
        assert_eq!((engine.retry(), world.open().len(), world.looks()), (None, 4, [4, 4]));
        world.rename(ROOT, "sessions");
        engine.load().await;
        assert_eq!(world.looks(), [4, 4]);
        world.change(ROOT, "rollout-a.jsonl");
        engine.load().await;
        assert_eq!((engine.retry(), world.looks()), (None, [0, 0]));
    });
}

#[test]
fn a_changed_watch_path_list_and_a_restored_optional_path_each_trigger_a_walk() {
    run(async {
        let cache = WatchedPath { optional: true, ..watched("/w/cache", "claude") };
        let engine = engine(folders(), vec![root(), cache]).await;
        let world = &engine.world;
        let is_open = |path: &str| world.open().contains(&norm(path));
        assert_eq!(engine.retry(), Some(60_000));
        engine.time_of_retry().await;
        // A missing optional path costs one stat for each reconcile until it exists.
        assert_eq!((world.looks(), engine.retry()), ([1, 0], Some(60_000)));
        world.make("/w/cache");
        engine.time_of_retry().await;
        assert_eq!((world.looks(), engine.retry()), ([1, 0], None));
        assert!(is_open("/w/cache"));
        // The source registry is a watch root: its change makes the next load dirty.
        let registry_change = async || {
            world.change(ROOT, "rollout-a.jsonl");
            engine.load().await;
        };
        registry_change().await;
        assert_eq!(world.looks(), [0, 0]);
        world.make("/w/extra");
        engine.paths.borrow_mut().push(watched("/w/extra", "claude"));
        registry_change().await;
        assert!(is_open("/w/extra"));
        engine.paths.borrow_mut().pop();
        registry_change().await;
        assert!(!is_open("/w/extra"));
        registry_change().await;
        assert_eq!(engine.retry(), None);
    });
}

/// `60 scans reuse list text only for equal ordered list fields`
#[test]
fn sixty_scans_reuse_list_text_only_for_equal_ordered_list_fields() {
    run(async {
        let list = Rc::new(RefCell::new(
            json!({ "threads": [{ "id": "a", "state": "working" }, { "id": "b", "state": "idle" }],
            "providers": [{ "id": "codex", "label": "", "status": "ready" }], "refreshIntervalMs": 2_000 }),
        ));
        let shown = list.clone();
        let load = move |now_ms, _| ready(Ok(board_of(&shown.borrow(), now_ms)));
        let engine = Engine::new(World::default(), vec![], load, |_| {});
        let mut last: Option<Rc<str>> = None;
        for scan in 0..60 {
            let is_even = scan % 12 == 0;
            match (scan % 6, &mut *list.borrow_mut()) {
                (0, list) if scan > 0 => list["threads"][0]["title"] = format!("Made-up {scan}").into(),
                (2, list) => list["threads"].as_array_mut().unwrap().reverse(),
                (3, list) => list["messages"] = json!([{ "from": "a", "to": "b", "atMs": scan }]),
                (4, list) => list["providers"][0]["status"] = if is_even { "warning" } else { "ready" }.into(),
                (5, list) => list["refreshIntervalMs"] = if scan % 12 == 5 { 5_000 } else { 2_000 }.into(),
                _ => {}
            }
            engine.clock.add(1);
            let board = engine.snapshot.load(true).await.unwrap();
            let text = engine.snapshot.list_text(&board);
            let mut wanted = js::parse(&board.borrow().to_json()).unwrap();
            wanted.as_object_mut().unwrap().shift_remove("generatedAtMs");
            wanted["summary"] = json!({});
            assert_eq!(*text, js::stringify(&wanted), "scan {scan}");
            let is_kept = last.as_ref().is_some_and(|last| Rc::ptr_eq(last, &text));
            assert_eq!(is_kept, last.as_ref() == Some(&text), "scan {scan}");
            assert!(scan % 6 != 1 || is_kept, "scan {scan}");
            last = Some(text);
        }
    });
}

/// A service with a watch of one folder, or of none.
async fn service(is_covered: bool, load: impl Fn(i64) -> LoadResult + 'static) -> Engine {
    service_with(is_covered, load, |_| {}).await
}

async fn service_with(
    is_covered: bool,
    load: impl Fn(i64) -> LoadResult + 'static,
    change: impl FnOnce(&mut SnapshotOptions),
) -> Engine {
    let world = World::default();
    world.make("/w/codex");
    let paths = is_covered.then(|| watched("/w/codex", "codex")).into_iter().collect();
    let options = |options: &mut SnapshotOptions| {
        options.is_service = true;
        options.debounce_ms = 250.0;
        change(options);
    };
    Engine::new(world, paths, move |now_ms, _| ready(load(now_ms)), options).start().await
}

fn working(now_ms: i64) -> Board {
    board_of(&json!({ "threads": [{ "id": "local", "state": "working" }], "refreshIntervalMs": 2_000 }), now_ms)
}

#[test]
fn service_mode_with_full_watch_coverage_scans_on_a_change_a_status_expiry_or_the_5_min_safety_scan() {
    run(async {
        let quiet = service(true, |now_ms| Ok(working(now_ms))).await;
        quiet.time(240_000).await;
        assert_eq!(quiet.scan_times(), [0]);
        quiet.time(60_000).await;
        assert_eq!(quiet.scan_times(), [0, 300_000]);
        // A watch event gives one follow-up scan.
        quiet.world.change("/w/codex", "state_5.sqlite-wal");
        quiet.time(5_000).await;
        assert_eq!(quiet.scan_times(), [0, 300_000, 302_000]);
        // A peer change writes no file: it gets the same one follow-up scan, also with no reader.
        quiet.snapshot.invalidate("peer-sessions", Invalidation::SOFT);
        quiet.time(5_000).await;
        assert_eq!(quiet.scan_times(), [0, 300_000, 302_000, 305_250]);
        let expiring = service(true, |now_ms| {
            let mut board = working(now_ms);
            board.hidden.next_status_check_at_ms = (now_ms + 7_000) as f64;
            Ok(board)
        });
        let expiring = expiring.await;
        expiring.time(8_000).await;
        assert_eq!(expiring.scan_times(), [0, 7_000]);
    });
}

/// A service whose check of the sources counts its calls, and finds one file while `is_changed`.
async fn checked(threads: Value, interval: u32) -> (Engine, Rc<Cell<u32>>, Rc<Cell<bool>>) {
    let (checks, is_changed) = (Rc::<Cell<u32>>::default(), Rc::<Cell<bool>>::default());
    let (count, has_change) = (checks.clone(), is_changed.clone());
    let check = move |_: &Board| -> LocalFuture<Result<Vec<SourceHint>, LoadError>> {
        count.set(count.get() + 1);
        let change = FileChange { file_path: "/made-up/rollout.jsonl".to_owned(), index: false };
        let found = has_change.get().then_some(SourceHint { source: "codex", change }).into_iter().collect();
        Box::pin(async { Ok(found) })
    };
    let list = json!({ "threads": threads, "refreshIntervalMs": interval });
    let load = move |now_ms| Ok(board_of(&list, now_ms));
    (service_with(true, load, |options| options.check_sources = Rc::new(check)).await, checks, is_changed)
}

#[test]
fn the_30_s_active_check_starts_a_scan_only_for_changed_local_working_or_waiting_sources() {
    run(async {
        for state in ["working", "waiting"] {
            let (engine, checks, is_changed) = checked(json!([{ "id": "local", "state": state }]), 2_000).await;
            engine.time(29_999).await;
            assert_eq!(checks.get(), 0);
            is_changed.set(true);
            engine.time(1).await;
            assert_eq!((checks.get(), engine.scan_times()), (1, vec![0, 30_000]));
        }
        let threads = json!([{ "state": "idle" }, { "state": "working", "remote": true }]);
        let (idle, checks, _) = checked(threads, 5_000).await;
        idle.time(240_000).await;
        assert_eq!((checks.get(), idle.scan_times()), (0, vec![0]));
    });
}

#[test]
fn service_list_events_follow_only_list_changes_also_with_a_reader_before_the_follow_up_timer() {
    run(async {
        let title = Rc::new(Cell::new("Made-up"));
        let shown = title.clone();
        let engine = service(true, move |now_ms| {
            let threads = json!([{ "id": "local", "title": shown.get(), "state": "idle" }]);
            Ok(board_of(&json!({ "threads": threads }), now_ms))
        });
        let engine = engine.await;
        let clients = Clients::new(&engine.snapshot, json!({})).await;
        let client = clients.connect().await;
        client.take(&engine.snapshot).await;
        for change in 0..10 {
            engine.world.change("/w/codex", &format!("rollout-{change}.jsonl"));
            for _ in 0..5 {
                engine.load().await;
                engine.time(200).await;
            }
        }
        assert_eq!(client.take(&engine.snapshot).await, [""; 0]);
        title.set("Changed");
        engine.snapshot.invalidate("peer-sessions", Invalidation::SOFT);
        assert_eq!(client.take(&engine.snapshot).await, [""; 0]);
        engine.time(250).await;
        assert_eq!(client.take(&engine.snapshot).await, ["dashboard\ndata: {\"reason\":\"peer-sessions\"}"]);
        assert_eq!(engine.load().await.borrow().threads[0].text(key::TITLE), "Changed");
        engine.snapshot.invalidate("sources-change", Invalidation::HARD);
        assert_eq!(client.take(&engine.snapshot).await, ["dashboard\ndata: {\"reason\":\"sources-change\"}"]);
    });
}

#[test]
fn service_mode_without_full_watch_coverage_keeps_the_2_s_scans_of_a_working_row() {
    run(async {
        let engine = service(false, |now_ms| Ok(working(now_ms))).await;
        engine.time(60_000).await;
        assert_eq!(engine.loads(), 31);
    });
}

#[test]
fn the_service_scan_interval_comes_from_the_local_rows_not_from_the_member_rows_of_the_json_interval() {
    run(async {
        let engine = service(false, |now_ms| {
            let threads = json!([{ "id": "m:member:row", "remote": true, "state": "working" }]);
            let mut board = board_of(&json!({ "threads": threads, "refreshIntervalMs": 2_000 }), now_ms);
            board.hidden.local_refresh_interval_ms = Some(5_000);
            Ok(board)
        });
        let engine = engine.await;
        engine.time(60_000).await;
        assert_eq!(engine.loads(), 13);
    });
}

/// `asb-service.test.mjs` 673: its second part.
#[test]
fn a_local_row_that_works_after_a_hard_change_gives_the_service_its_2_s_scans() {
    run(async {
        let is_working = Rc::<Cell<bool>>::default();
        let works = is_working.clone();
        let engine = service(false, move |now_ms| {
            let state = if works.get() { "working" } else { "idle" };
            let threads = json!([{ "id": "local", "state": state }, { "id": "m:member:row", "remote": true, "state": "working" }]);
            let mut board = board_of(&json!({ "threads": threads, "refreshIntervalMs": 2_000 }), now_ms);
            board.hidden.local_refresh_interval_ms = Some(if works.get() { 2_000 } else { 5_000 });
            Ok(board)
        });
        let engine = engine.await;
        engine.time(5_000).await;
        is_working.set(true);
        engine.snapshot.invalidate("test", Invalidation::HARD);
        engine.time(9_000).await;
        assert_eq!(engine.scan_times(), [0, 5_000, 10_000, 12_000, 14_000]);
    });
}
