//! The parts of `asb-server.test.mjs`, `switchboard.test.mjs`, and `app-sources.test.mjs` that need only the snapshot. The routes have the other half.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

use asb_core::js::Lossless;
use asb_core::sources::{AppSourceRegistry, RegistryOptions};
use asb_engine::snapshot::{EventFields, Opens, Raise};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Map;
use sha2::{Digest, Sha256};

use super::world::{Engine, LoadResult, World, ready, timers_of};
use super::*;
use crate::support::at;

/// A snapshot with no watch.
fn engine(load: impl Fn(i64) -> LocalFuture<LoadResult> + 'static) -> Engine {
    Engine::new(World::default(), vec![], move |now_ms, _| load(now_ms), |options| options.watch_paths = None)
}

fn titled(title: &str, now_ms: i64) -> Board {
    board_of(&json!({ "threads": [{ "id": "one", "title": title }] }), now_ms)
}

fn title_of(board: &SharedBoard) -> String {
    board.borrow().threads[0].text(key::TITLE).to_owned()
}

#[test]
fn a_second_open_of_the_same_row_shares_the_first_spawn_and_drops_its_token() {
    run(async {
        let opened: Events = Rc::default();
        let opens = Opens::<&'static str>::default();
        let one = row(&json!({ "id": "one" }));
        let (release, gate) = oneshot::channel::<()>();
        let (first, second) = (opened.clone(), opened.clone());
        let first = opens.open_once(&one, None, async move {
            first.borrow_mut().push("first".to_owned());
            let _ = gate.await;
            "mock"
        });
        let second = opens.open_once(&one, None, async move {
            second.borrow_mut().push("second".to_owned());
            "other"
        });
        let release = async {
            settle().await;
            release.send(()).unwrap();
        };
        assert_eq!(tokio::join!(first, second, release), (Some("mock"), Some("mock"), ()));
        assert_eq!(opened.take(), ["first"]);
        // The next open after the end is a new one.
        assert_eq!(opens.open_once(&one, None, async { "new" }).await, Some("new"));
    });
}

#[test]
fn forced_reads_during_a_scan_share_one_scan_that_starts_after_them() {
    run(async {
        let title = Rc::new(Cell::new("old"));
        let has_fault = Rc::<Cell<bool>>::default();
        let (release, gate) = oneshot::channel::<()>();
        let gate = Cell::new(Some(gate));
        let (shown, fault) = (title.clone(), has_fault.clone());
        let engine = engine(move |now_ms| {
            if fault.take() {
                return ready(Err(LoadError::new("Scan failed")));
            }
            let (board, gate) = (titled(shown.get(), now_ms), gate.take());
            Box::pin(async move {
                if let Some(gate) = gate {
                    let _ = gate.await;
                }
                Ok(board)
            })
        });
        let snapshot = &engine.snapshot;
        let first = snapshot.load(false);
        settle().await;
        // A change of the sources during the scan is in the reply of a forced read, too.
        title.set("new");
        let forced = [(); 3].map(|()| snapshot.load(true));
        release.send(()).unwrap();
        assert_eq!(title_of(&first.await.unwrap()), "old");
        for board in forced {
            assert_eq!(title_of(&board.await.unwrap()), "new");
        }
        assert_eq!(engine.loads(), 2);
        snapshot.load(true).await.unwrap();
        assert_eq!(engine.loads(), 3);
        has_fault.set(true);
        let (failing, after_failure) = (snapshot.load(true), snapshot.load(true));
        assert_eq!(failing.await.unwrap_err().message, "Scan failed");
        assert_eq!(title_of(&after_failure.await.unwrap()), "new");
        assert_eq!(engine.loads(), 5);
    });
}

#[test]
fn a_successful_open_is_not_hidden_by_a_scan_that_finished_while_the_app_opened() {
    run(async {
        let is_acknowledged = Rc::<Cell<bool>>::default();
        let is_read = is_acknowledged.clone();
        let engine = engine(move |now_ms| {
            ready(Ok(board_of(&json!({ "threads": [{ "id": "one", "unread": !is_read.get() }] }), now_ms)))
        });
        let snapshot = &engine.snapshot;
        let is_unread = async |force| {
            let board = snapshot.load(force).await.unwrap();
            board.borrow().threads[0].fields["unread"] == true
        };
        assert!(is_unread(false).await);
        let shown = snapshot.cached().unwrap();
        let (opens, one) = (Opens::<&'static str>::default(), shown.borrow().threads[0].clone());
        let (release, gate) = oneshot::channel::<()>();
        // The open route: the open of the app, then the change of its row.
        let open = async {
            let opened = opens.open_once(&one, None, async move {
                let _ = gate.await;
                is_acknowledged.set(true);
                shown.borrow_mut().threads[0].set("unread", false);
                "mock"
            });
            let method = opened.await;
            snapshot.invalidate("asb-open", Invalidation::SOFT);
            method
        };
        let reader = async {
            settle().await;
            assert!(is_unread(true).await);
            assert_eq!(engine.loads(), 2);
            release.send(()).unwrap();
        };
        assert_eq!(tokio::join!(open, reader), (Some("mock"), ()));
        assert!(!is_unread(false).await);
        assert_eq!(engine.loads(), 3);
    });
}

/// The completion mark of the second list needs the tracker.
#[test]
fn asb_shares_concurrent_loads_and_uses_the_active_fallback_clock_without_forced_scans() {
    run(async {
        let (release, gate) = oneshot::channel::<()>();
        let gate = Cell::new(Some(gate));
        let engine = engine(move |now_ms| {
            let gate = gate.take();
            let (state, interval) = if gate.is_some() { ("working", 2_000) } else { ("idle", 5_000) };
            let list = json!({ "threads": [{ "id": "one", "state": state }], "refreshIntervalMs": interval });
            Box::pin(async move {
                if let Some(gate) = gate {
                    let _ = gate.await;
                }
                Ok(board_of(&list, now_ms))
            })
        });
        let snapshot = &engine.snapshot;
        let first = snapshot.load(false);
        settle().await;
        assert_eq!(engine.loads(), 1);
        let concurrent = snapshot.load(false);
        settle().await;
        release.send(()).unwrap();
        let (first, concurrent) = (first.await.unwrap(), concurrent.await.unwrap());
        assert!(Rc::ptr_eq(&first, &concurrent));
        assert_eq!(first.borrow().threads[0].text(key::STATE), "working");
        for (wait_ms, state, loads) in [(1_999, "working", 1), (1, "idle", 2), (0, "idle", 2)] {
            engine.clock.add(wait_ms);
            assert_eq!(engine.load().await.borrow().threads[0].text(key::STATE), state);
            assert_eq!(engine.loads(), loads);
        }
    });
}

/// The refusal of a row whose store changed needs the open route.
#[test]
fn external_registry_edits_have_a_polling_fallback() {
    run(async {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().to_str().unwrap();
        let (second, changed) = (at(&folder, "second"), at(&folder, "changed"));
        [&second, &changed].into_iter().for_each(|folder| fs::create_dir(folder).unwrap());
        let launcher_name =
            if cfg!(windows) { ".local/bin/chatgpt-personal.exe" } else { ".local/bin/chatgpt-personal" };
        let launcher = at(&folder, launcher_name);
        fs::create_dir_all(at(&folder, ".local/bin")).unwrap();
        fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        let options = RegistryOptions::new(home, &Env::new(), Platform::CURRENT);
        let registry = AppSourceRegistry::new(&RegistryOptions { discover_personal: false, ..options }).unwrap();
        let source = json!({ "provider": "codex", "label": "App second", "dataDir": second, "launcher": launcher, "enabled": true });
        registry.update(&Lossless::from(source), None).unwrap();
        let file = registry.config_path().to_owned();
        // One row for the store of each profile that a person added.
        let engine = engine(move |now_ms| {
            let sources = registry.read().into_iter().filter(|source| !source.is_builtin() && source.is_enabled());
            let rows: Vec<Value> = sources.map(|source| json!({ "id": source.data_dir() })).collect();
            ready(Ok(board_of(&json!({ "threads": rows }), now_ms)))
        });
        let stores = async |wait_ms| {
            engine.clock.add(wait_ms);
            let board = engine.load().await;
            let board = board.borrow();
            board.threads.iter().map(|row| row.text(key::ID).to_owned()).collect::<Vec<_>>()
        };
        let edit = |field: &str, value: Value| {
            let mut stored: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            let sources = stored["sources"].as_array_mut().unwrap();
            sources.iter_mut().find(|source| source["builtin"] != true).unwrap()[field] = value;
            fs::write(&file, stored.to_string()).unwrap();
        };
        assert_eq!(stores(0).await, [second.as_str()]);
        edit("dataDir", changed.as_str().into());
        assert_eq!(stores(4_999).await, [second.as_str()]);
        assert_eq!(stores(2).await, [changed.as_str()]);
        edit("enabled", false.into());
        assert_eq!(stores(5_001).await, [""; 0]);
        assert_eq!(engine.loads(), 3);
    });
}

/// `a repeated dashboard request serializes the list ... one time, and each change to the list gives a new tag and body`: the text of the list is the
/// input of the tag.
#[test]
fn a_repeated_read_makes_the_list_text_one_time_and_each_change_of_the_list_gives_a_new_text() {
    run(async {
        let first = json!({ "providers": [{ "id": "codex", "label": "", "status": "ready", "message": "ok" }],
            "threads": [{ "id": "one", "title": "A" }], "persistentUnread": false });
        let list = Rc::new(RefCell::new(first.clone()));
        let shown = list.clone();
        let engine = engine(move |now_ms| ready(Ok(board_of(&shown.borrow(), now_ms))));
        let text = async || {
            engine.clock.add(1);
            let board = engine.snapshot.load(true).await.unwrap();
            let text = engine.snapshot.list_text(&board);
            assert!(Rc::ptr_eq(&text, &engine.snapshot.list_text(&board)));
            text
        };
        let first_text = text().await;
        assert!(Rc::ptr_eq(&first_text, &text().await));
        let changes: [fn(&mut Value); 5] = [
            |list| list["threads"][0]["title"] = "B".into(),
            |list| list["providers"][0]["message"] = "Not found".into(),
            |list| list["persistentUnread"] = true.into(),
            |list| list["refreshIntervalMs"] = 2_000.into(),
            |list| list["messages"] = json!([{ "from": "two", "to": "one", "atMs": 1 }]),
        ];
        for (index, change) in changes.iter().enumerate() {
            change(&mut list.borrow_mut());
            assert_ne!(first_text, text().await, "change {index}");
            list.replace(first.clone());
            assert_eq!(first_text, text().await, "change {index}");
        }
    });
}

/// `Keep reuses warm snapshots ...`: a user action changes its row in place, and needs no scan.
#[test]
fn a_user_action_changes_its_row_in_place_with_a_new_list_text_and_no_scan() {
    run(async {
        let engine = engine(|now_ms| ready(Ok(titled("A", now_ms))));
        let board = engine.load().await;
        let text = engine.snapshot.list_text(&board);
        for (click, title) in ["B", "C", "D"].into_iter().enumerate() {
            board.borrow_mut().threads[0].set(key::TITLE, title);
            engine.snapshot.invalidate("result", Invalidation::IN_PLACE);
            let kept = engine.load().await;
            assert!(Rc::ptr_eq(&kept, &board), "click {click}");
            let next = engine.snapshot.list_text(&kept);
            assert!(next != text && next.contains(&format!("\"title\":\"{title}\"")), "click {click}");
        }
        assert_eq!(engine.loads(), 1);
        // The next scan has the first title again.
        assert_eq!(engine.snapshot.list_text(&engine.snapshot.load(true).await.unwrap()), text);
    });
}

#[test]
fn only_a_service_engine_advertises_events_for_every_list_change_in_the_connected_event() {
    run(async {
        for is_service in [true, false] {
            let load = |now_ms, _| ready(Ok(titled("A", now_ms)));
            let engine = Engine::new(World::default(), vec![], load, |options| options.is_service = is_service);
            let clients = Clients::new(&engine.snapshot, json!({ "uiClient": false })).await;
            let client = clients.connect().await;
            let data = json!({ "reason": "connected", "listEvents": is_service, "uiClient": false });
            assert_eq!(client.events.take(), [format!("connected\ndata: {data}")]);
        }
    });
}

#[test]
fn each_dashboard_event_carries_the_panel_tag_of_the_list_that_a_reader_gets_then() {
    run(async {
        let shown: Rc<RefCell<Option<Snapshot>>> = Rc::default();
        let of_fields = shown.clone();
        let tag = |text: &str| URL_SAFE_NO_PAD.encode(Sha256::digest(text))[..16].to_owned();
        let fields: EventFields = Rc::new(move |_| {
            let shown = of_fields.clone();
            Box::pin(async move {
                yield_now().await;
                let snapshot = shown.borrow().clone()?;
                let text = snapshot.list_text(&snapshot.cached()?);
                Some(Map::from_iter([("panel".to_owned(), tag(&text).into())]))
            })
        });
        let title = Rc::new(Cell::new("A"));
        let title_now = title.clone();
        let load = move |now_ms, _| ready(Ok(titled(title_now.get(), now_ms)));
        let engine = Engine::new(World::default(), vec![], load, |options| options.event_fields = Some(fields));
        let snapshot = &engine.snapshot;
        *shown.borrow_mut() = Some(snapshot.clone());
        let clients = Clients::new(snapshot, json!({})).await;
        let client = clients.connect().await;
        client.events.take();
        let next = async |reason: &str| {
            settle().await;
            let text = snapshot.list_text(&snapshot.cached().unwrap());
            let event = json!({ "reason": reason, "panel": tag(&text) });
            assert_eq!(client.take(snapshot).await, [format!("dashboard\ndata: {event}")]);
            tag(&text)
        };
        let board = engine.load().await;
        let first = next("status-check").await;
        snapshot.invalidate("made-up", Invalidation::IN_PLACE);
        assert_eq!(next("made-up").await, first);
        board.borrow_mut().threads[0].set(key::PENDING, true);
        snapshot.invalidate("made-up", Invalidation::IN_PLACE);
        let counted = next("made-up").await;
        assert_ne!(counted, first);
        title.set("B");
        snapshot.load(true).await.unwrap();
        assert_ne!(next("status-check").await, counted);
        shown.borrow_mut().take();
    });
}

/// A scan can close a waiting approval and send its event. The list of this scan is not there yet.
#[test]
fn an_event_that_a_scan_sends_has_no_panel_tag_of_the_list_that_comes_after_it() {
    run(async {
        let shown: Rc<RefCell<Option<Snapshot>>> = Rc::default();
        let of_load = shown.clone();
        let load = move |now_ms, _| {
            if let Some(snapshot) = &*of_load.borrow() {
                snapshot.invalidate("asb-agent-wait", Invalidation::SOFT);
            }
            ready(Ok(titled("A", now_ms)))
        };
        let fields: EventFields = Rc::new(|board| {
            Box::pin(async move { board.map(|_| Map::from_iter([("panel".to_owned(), json!("tag"))])) })
        });
        let engine = Engine::new(World::default(), vec![], load, |options| options.event_fields = Some(fields));
        let snapshot = &engine.snapshot;
        engine.load().await;
        let clients = Clients::new(snapshot, json!({})).await;
        let client = clients.connect().await;
        client.take(snapshot).await;
        snapshot.invalidate("asb-sources", Invalidation::HARD);
        *shown.borrow_mut() = Some(snapshot.clone());
        snapshot.load(true).await.unwrap();
        shown.borrow_mut().take();
        settle().await;
        let events = client.take(snapshot).await;
        let texts = [r#"{"reason":"asb-sources"}"#, r#"{"reason":"asb-agent-wait"}"#];
        assert_eq!(events[..2], texts.map(|data| format!("dashboard\ndata: {data}")));
        assert!(events[2..].iter().all(|event| event.contains(r#""panel":"tag""#)) && events.len() > 2, "{events:?}");
    });
}

#[test]
fn a_scan_that_runs_at_the_close_ends_with_no_timer() {
    run(async {
        let (release, gate) = oneshot::channel::<()>();
        let gate = Cell::new(Some(gate));
        let load = move |now_ms, _| -> LocalFuture<LoadResult> {
            let gate = gate.take();
            Box::pin(async move {
                let _ = gate.unwrap().await;
                let list = json!({ "threads": [{ "id": "one", "state": "working" }], "refreshIntervalMs": 2_000 });
                Ok(board_of(&list, now_ms))
            })
        };
        let engine = Engine::new(World::default(), vec![], load, |options| options.is_service = true).start().await;
        let reader = engine.snapshot.load(false);
        engine.snapshot.close();
        release.send(()).unwrap();
        assert_eq!(reader.await.unwrap().borrow().threads.len(), 1);
        settle().await;
        assert_eq!(timers_of(&engine.snapshot), [None; 4]);
        engine.time(600_000).await;
        assert_eq!(engine.loads(), 1);
    });
}

#[test]
fn the_time_after_a_change_comes_from_the_environment() {
    let world = Rc::new(World::default());
    let debounce = |text: Option<&str>| {
        let name = "DASHBOARD_WATCH_DEBOUNCE_MS".to_owned();
        let env: Env = text.map(|text| (name, text.to_owned())).into_iter().collect();
        let load = Rc::new(|_| ready(Err(LoadError::new("no scan"))));
        SnapshotOptions::new(&env, world.clone(), TestClock::at(NOW).clock(), load).debounce_ms
    };
    assert_eq!([None, Some("750"), Some("0"), Some("x")].map(debounce), [500.0, 750.0, 0.0, 500.0]);
}

#[test]
fn an_open_raises_the_same_target_at_most_once_in_2_s() {
    let engine = engine(|now_ms| ready(Ok(titled("A", now_ms))));
    let window = |pid, title: Option<&str>| Raise::Window { pid, title: title.map(str::to_owned) };
    let raise = |after_ms: i64, raise: Raise| {
        engine.clock.add(after_ms);
        engine.snapshot.raise(raise)
    };
    assert!(raise(0, window(7, None)));
    assert!(!raise(1_999, window(7, Some(""))));
    assert!(raise(0, window(7, Some("Made-up"))) && raise(0, window(8, None)) && raise(0, Raise::App("7".to_owned())));
    assert!(raise(1, window(7, None)));
    // When the clock goes back, an old time does not hold the target back.
    assert!(raise(-1, window(7, None)));
}
