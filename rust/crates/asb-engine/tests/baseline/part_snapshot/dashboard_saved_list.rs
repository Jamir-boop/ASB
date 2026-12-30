//! `dashboard-saved-list.test.mjs`: the last list of the board on the disk.

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt as _, symlink};

use asb_core::folder::read_dir_sorted;
use asb_core::path::dirname;
use asb_engine::saved_list::WRITE_MS;
use tempfile::TempDir;
use tokio::sync::Semaphore;

use super::world::World;
use super::*;
use crate::support::at;

const MACHINE: &str = "0123456789abcdef";

fn revision() -> String {
    "a".repeat(64)
}

/// A made-up list; the member row and its message stand for a machine group.
fn list() -> Value {
    json!({
        "providers": [{ "id": "codex", "label": "Codex", "status": "ready" }],
        "threads": [
            { "id": "local-1", "title": "Synthetic one", "cwd": "/made-up/one", "state": "idle", "pending": true, "updatedAtMs": NOW - 1_000 },
            { "id": "local-2", "title": "Synthetic two", "cwd": "/made-up/two", "state": "working", "pending": false, "updatedAtMs": NOW - 2_000 },
            { "id": "m:ffffffffffffffff:r", "title": "Member row", "remote": true, "state": "working", "pending": true, "updatedAtMs": NOW },
        ],
        "messages": [
            { "from": "local-1", "to": "local-2", "atMs": NOW - 500 },
            { "from": "m:ffffffffffffffff:r", "to": "local-1", "atMs": NOW - 400 },
        ],
        "pinnedOrder": ["local-1", "m:ffffffffffffffff:r"],
        "persistentUnread": true,
    })
}

/// A saved file as the engine writes it.
fn record() -> Value {
    json!({ "version": 1, "machineId": MACHINE, "sourcesRevision": revision(), "savedAtMs": NOW - 5_000, "list": {
        "providers": [{ "id": "codex", "label": "Codex", "status": "ok" }],
        "threads": [{ "id": "saved-1", "title": "Saved", "state": "idle", "pending": true }],
        "summary": { "needs": 1, "working": 0, "total": 1 }, "sourcesRevision": revision(),
    } })
}

fn fresh() -> Value {
    json!({ "threads": [{ "id": "new", "title": "Fresh", "state": "idle" }] })
}

/// A scan takes one permit at its end.
type Gate = Rc<Semaphore>;

fn open_gate() -> Gate {
    Rc::new(Semaphore::new(100))
}

fn closed_gate() -> Gate {
    Rc::new(Semaphore::new(0))
}

/// The state folder of a made-up engine.
struct Folder {
    #[cfg_attr(not(unix), allow(dead_code))]
    root: TempDir,
    file: String,
    clock: TestClock,
}

#[cfg(unix)]
fn set_mode(path: &str, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn mode(path: &str) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

impl Folder {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let file = at(&root, "asb/last-list.json");
        fs::create_dir(dirname(&file)).unwrap();
        #[cfg(unix)]
        set_mode(dirname(&file), 0o700);
        Self { root, file, clock: TestClock::at(NOW) }
    }

    fn with_file(record: &Value) -> Self {
        let folder = Self::new();
        folder.write(&js::stringify(record));
        folder
    }

    fn write(&self, text: &str) {
        fs::write(&self.file, text).unwrap();
        #[cfg(unix)]
        set_mode(&self.file, 0o600);
    }

    fn text(&self) -> Option<String> {
        fs::read_to_string(&self.file).ok()
    }

    fn saved(&self) -> Value {
        js::parse(&self.text().unwrap()).unwrap()
    }

    /// An engine whose scans end when `gate` is open.
    fn engine_with(&self, is_service: bool, list: &Rc<RefCell<Value>>, gate: &Gate) -> Snapshot {
        let (clock, list, gate) = (self.clock.clone(), list.clone(), gate.clone());
        let load = move |_| -> LocalFuture<Result<Board, LoadError>> {
            let (clock, list, gate) = (clock.clone(), list.clone(), gate.clone());
            Box::pin(async move {
                gate.acquire().await.unwrap().forget();
                let board = board_of(&list.borrow(), clock.now());
                Ok(board)
            })
        };
        let mut options =
            SnapshotOptions::new(&Env::new(), Rc::new(World::default()), self.clock.clock(), Rc::new(load));
        options.is_service = is_service;
        options.saved_list_file = self.file.clone();
        options.machine_id = Rc::new(|| MACHINE.to_owned());
        options.sources_revision = Rc::new(|| Box::pin(async { Ok(Some(revision())) }));
        let snapshot = Snapshot::new(options);
        snapshot.start();
        snapshot
    }

    fn engine(&self, list: Value) -> Snapshot {
        self.engine_with(true, &Rc::new(RefCell::new(list)), &open_gate())
    }

    /// The list of the file for a new engine whose first scan does not end.
    async fn stale(&self) -> Option<Value> {
        let engine = self.engine_with(true, &Rc::new(RefCell::new(fresh())), &closed_gate());
        let stale = engine.stale_list().await;
        engine.close();
        stale.map(|stale| js::parse(&stale.text).unwrap())
    }
}

fn ids(list: &Value) -> Vec<&str> {
    list["threads"].as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap()).collect()
}

/// `a restarted snapshot serves the same local rows as the scan that saved them`, with made-up rows. The rows of a session store are a test of 2D.
#[test]
fn a_restarted_snapshot_serves_the_same_local_rows_as_the_scan_that_saved_them() {
    run(async {
        let folder = Folder::new();
        let mut list = list();
        list["sourcesRevision"] = revision().into();
        let engine = folder.engine(list);
        let board = engine.load(true).await.unwrap();
        settle_files().await;
        let live = js::parse(&engine.list_text(&board)).unwrap();
        let stale = folder.stale().await.unwrap();
        assert_eq!(stale["threads"].as_array().unwrap()[..], live["threads"].as_array().unwrap()[..2]);
    });
}

#[test]
fn the_saved_row_list_keeps_the_model_and_effort_of_a_row_and_no_message_text() {
    run(async {
        let folder = Folder::new();
        let rows = json!([{ "id": "local-1", "state": "idle", "model": "claude-opus-5-5", "effort": "max" }, { "id": "local-2", "state": "idle" }]);
        folder.engine(json!({ "threads": rows })).load(true).await.unwrap();
        settle_files().await;
        assert_eq!(folder.saved()["list"]["threads"], rows);
    });
}

/// `the saved list contains neither pending question nor approval text ...`: the text and the approval are hidden fields of a row or fields of the reply.
#[test]
fn the_saved_list_has_no_question_text_of_a_row() {
    run(async {
        let folder = Folder::new();
        let engine = folder.engine_with(true, &Rc::new(RefCell::new(list())), &open_gate());
        let board = engine.load(true).await.unwrap();
        // Before the write, which is a later task.
        board.borrow_mut().threads[0].hidden.question_text = Some("MARKERQUESTION".to_owned());
        settle_files().await;
        assert!(!folder.text().unwrap().contains("MARKERQUESTION"));
        assert_eq!(ids(&folder.saved()["list"]), ["local-1", "local-2"]);
    });
}

#[test]
fn a_scan_saves_the_private_list_0600_in_0700_with_the_version_machine_revision_and_no_member_rows() {
    run(async {
        let folder = Folder::new();
        folder.engine(list()).load(true).await.unwrap();
        settle_files().await;
        #[cfg(unix)]
        assert_eq!((mode(dirname(&folder.file)), mode(&folder.file)), (0o700, 0o600));
        let saved = folder.saved();
        let keys: Vec<_> = saved.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["version", "machineId", "sourcesRevision", "savedAtMs", "list"]);
        assert_eq!((&saved["version"], &saved["machineId"]), (&json!(1), &json!(MACHINE)));
        assert_eq!((&saved["sourcesRevision"], &saved["savedAtMs"]), (&json!(revision()), &json!(NOW)));
        let list = &saved["list"];
        assert_eq!(ids(list), ["local-1", "local-2"]);
        assert_eq!(list["messages"], json!([{ "from": "local-1", "to": "local-2", "atMs": NOW - 500 }]));
        assert_eq!(list["pinnedOrder"], json!(["local-1"]));
        assert_eq!(list["summary"], json!({ "needs": 1, "working": 1, "total": 2 }));
        assert!(list.get("generatedAtMs").is_none());
    });
}

/// A list from a build that saved the message field of every row: the stale read serves it, and the next save drops both keys.
#[test]
fn the_saved_last_list_never_carries_can_message_or_message_reason() {
    run(async {
        let with_message = |mut list: Value| {
            for row in list["threads"].as_array_mut().unwrap() {
                row["canMessage"] = false.into();
                row["messageReason"] = "relay".into();
            }
            list
        };
        let mut old = record();
        // Saved 60 s ago, so the first scan may write again (a save inside 30 s of the last one is held).
        old["savedAtMs"] = (NOW - 60_000).into();
        old["list"] = with_message(old["list"].take());
        let folder = Folder::with_file(&old);
        assert_eq!(folder.stale().await.unwrap()["threads"][0]["messageReason"], "relay");
        folder.engine(with_message(list())).load(true).await.unwrap();
        settle_files().await;
        let saved = folder.saved();
        assert_eq!(ids(&saved["list"]), ["local-1", "local-2"]);
        let text = folder.text().unwrap();
        assert!(!text.contains("canMessage") && !text.contains("messageReason"));
        assert_eq!(read_dir_sorted(dirname(&folder.file)).unwrap(), ["last-list.json"]);
    });
}

#[test]
fn the_save_stays_off_the_scan_path_the_scan_ends_before_the_write_is_tried() {
    run(async {
        let folder = Folder::new();
        folder.engine(list()).load(true).await.unwrap();
        assert_eq!(folder.text(), None);
        settle_files().await;
        assert!(folder.text().is_some());
    });
}

#[test]
fn a_second_scan_with_the_same_list_writes_nothing_and_at_most_one_write_runs_in_30_s() {
    run(async {
        let folder = Folder::new();
        let shown = Rc::new(RefCell::new(list()));
        let engine = folder.engine_with(true, &shown, &open_gate());
        let saved_after = async |wait_ms: i64| {
            folder.clock.add(wait_ms);
            engine.load(true).await.unwrap();
            settle_files().await;
            folder.saved()["savedAtMs"].as_i64().unwrap() - NOW
        };
        assert_eq!(saved_after(0).await, 0);
        assert_eq!(saved_after(WRITE_MS as i64).await, 0);
        shown.borrow_mut()["threads"][0]["title"] = "Changed".into();
        // The scan with the same list wrote nothing, so it does not hold this one back.
        assert_eq!(saved_after(1).await, WRITE_MS as i64 + 1);
        shown.borrow_mut()["threads"][0]["title"] = "Changed again".into();
        assert_eq!(saved_after(WRITE_MS as i64 - 1).await, WRITE_MS as i64 + 1);
        assert_eq!(saved_after(1).await, 60_001);
    });
}

/// `npm start and a test without the option write nothing and read nothing`
#[test]
fn an_engine_that_is_no_service_writes_nothing_and_reads_nothing() {
    run(async {
        let mut old = record();
        old["savedAtMs"] = (NOW - 60_000).into();
        let folder = Folder::with_file(&old);
        let engine = folder.engine_with(false, &Rc::new(RefCell::new(list())), &open_gate());
        assert_eq!(engine.stale_list().await, None);
        engine.load(true).await.unwrap();
        settle_files().await;
        assert_eq!(engine.stale_list().await, None);
        assert_eq!(folder.saved(), old);
    });
}

/// `a new engine answers ?stale=1 at once while a plain read waits for the first scan`, and `the startup list is the saved file once, and the first scan
/// replaces it`.
#[test]
fn the_startup_list_is_the_saved_file_once_and_the_first_scan_replaces_it() {
    run(async {
        let folder = Folder::with_file(&record());
        let gate = closed_gate();
        let engine = folder.engine_with(true, &Rc::new(RefCell::new(fresh())), &gate);
        for _ in 0..2 {
            let stale = engine.stale_list().await.unwrap();
            assert_eq!(stale.saved_at_ms, (NOW - 5_000) as f64);
            assert_eq!(js::parse(&stale.text).unwrap(), record()["list"]);
        }
        let reader = spawn_local(engine.load(false));
        settle().await;
        assert!(!reader.is_finished());
        gate.add_permits(1);
        let board = reader.await.unwrap().unwrap();
        assert_eq!(board.borrow().threads[0].text(key::ID), "new");
        assert_eq!(engine.stale_list().await, None);
    });
}

#[test]
fn a_damaged_wrong_open_too_large_or_symlinked_file_is_ignored() {
    type Damage = fn(&Folder);
    let of_list: [(&str, Value); 11] = [
        ("providers", json!(null)),
        ("providers", json!([null])),
        ("providers", json!([{ "id": "codex", "message": 42 }])),
        ("providers", json!([[]])),
        ("messages", json!({})),
        ("messages", json!([[]])),
        ("threads", json!([[]])),
        ("pinnedOrder", json!([1])),
        ("summary", json!({ "needs": 0, "working": 0, "total": -1 })),
        ("refreshIntervalMs", json!("x")),
        ("unexpected", json!(true)),
    ];
    let of_record = [
        ("version", json!(2)),
        ("machineId", json!("ffffffffffffffff")),
        ("sourcesRevision", json!("b".repeat(64))),
        ("savedAtMs", json!(0)),
    ];
    let of_file: &[(&str, Damage)] = &[
        ("damaged JSON", |folder| folder.write("{\"version\":1,")),
        #[cfg(unix)]
        ("an open file", |folder| set_mode(&folder.file, 0o644)),
        #[cfg(unix)]
        ("an open folder", |folder| set_mode(dirname(&folder.file), 0o755)),
        #[cfg(unix)]
        ("a symlink", |folder| {
            let target = folder.root.path().join("target.json");
            fs::rename(&folder.file, &target).unwrap();
            symlink(target, &folder.file).unwrap();
        }),
        ("too large", |folder| folder.write(&" ".repeat(16 * 1024 * 1024 + 1))),
        ("no file", |folder| fs::remove_file(&folder.file).unwrap()),
    ];
    run(async {
        assert!(Folder::with_file(&record()).stale().await.is_some());
        for (key, value) in of_list {
            let mut record = record();
            record["list"][key] = value.clone();
            assert_eq!(Folder::with_file(&record).stale().await, None, "{key} {value}");
        }
        for (key, value) in of_record {
            let mut record = record();
            record[key] = value.clone();
            assert_eq!(Folder::with_file(&record).stale().await, None, "{key} {value}");
        }
        for (name, damage) in of_file {
            let folder = Folder::with_file(&record());
            damage(&folder);
            assert_eq!(folder.stale().await, None, "{name}");
        }
    });
}

/// The panel and Needs you of this list are tests of 2E.
#[test]
fn a_retired_duet_row_never_appears_in_the_first_list_or_the_next_save() {
    run(async {
        let mut old = record();
        old["savedAtMs"] = (NOW - 60_000).into();
        old["list"]["threads"][0]["pending"] = false.into();
        let duet = json!({ "id": "old", "provider": "claude-duet", "state": "waiting", "pending": true });
        old["list"]["threads"].as_array_mut().unwrap().push(duet);
        old["list"]["summary"]["total"] = 2.into();
        let folder = Folder::with_file(&old);
        let stale = folder.stale().await.unwrap();
        assert_eq!(
            (ids(&stale), &stale["summary"]),
            (vec!["saved-1"], &json!({ "needs": 0, "working": 0, "total": 1 }))
        );
        folder.engine(fresh()).load(true).await.unwrap();
        settle_files().await;
        assert_eq!(ids(&folder.saved()["list"]), ["new"]);
    });
}

#[test]
fn an_engine_that_closes_during_its_scan_writes_no_list() {
    run(async {
        let folder = Folder::new();
        let gate = closed_gate();
        let engine = folder.engine_with(true, &Rc::new(RefCell::new(list())), &gate);
        let reader = engine.load(false);
        settle().await;
        engine.close();
        gate.add_permits(1);
        reader.await.unwrap();
        settle_files().await;
        assert_eq!(folder.text(), None);
    });
}
