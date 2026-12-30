//! App profiles, the kitty window of an agy session, and the OpenCode apps, over the real readers.

use std::sync::Mutex;

use asb_core::focus::AGY_FOCUS_ERROR;
use asb_core::sources::{AppSourceRegistry, RegistryOptions, SourceError, app_sources_revision};
use asb_engine::sources::SourceRegistry;
use asb_engine::watchers::WatchEvent;

use super::world::{find, route};
use super::*;
use crate::part_rows::stores::{CODEX_TABLE, OPENCODE_TABLES, codex_row};

const UUID: &str = "123e4567-e89b-12d3-a456-426614174000";
const LAUNCHER: &str = ".local/bin/chatgpt-personal";

/// A home with a second Codex profile and its launcher. Both `second` and `changed` have a session.
struct Profiles {
    world: World,
    registry: Arc<AppSourceRegistry>,
    /// The starts of launchers, for a test that starts none.
    starts: Arc<Mutex<Vec<String>>>,
}

impl Profiles {
    async fn new(is_start_real: bool) -> Self {
        let home = Home::new();
        home.put(&format!("<home>/{LAUNCHER}"), "#!/bin/sh\nexit 0\n", NOW, 0o755);
        for folder in ["second", "changed"] {
            let rollout = home.at(&format!("{folder}/rollout.jsonl"));
            home.put(&rollout, "", NOW, 0o600);
            let row = codex_row(UUID, &rollout, "Made up", "vscode", NOW - 1_000);
            home.sql(&format!("<home>/{folder}/state_5.sqlite"), &format!("{CODEX_TABLE}{row}"));
        }
        let options = RegistryOptions {
            discover_personal: false,
            ..RegistryOptions::new(home.path(), &home.env(), Platform::Linux)
        };
        let registry = Arc::new(AppSourceRegistry::new(&options).unwrap());
        let source = json!({ "provider": "codex", "label": "App second", "dataDir": home.at("second"), "launcher": home.at(LAUNCHER),
            "enabled": true });
        registry.update(&source.into(), None).unwrap();
        let (sources, starts) = (registry.clone(), Arc::<Mutex<Vec<String>>>::default());
        let started = starts.clone();
        let world = World::of(home, TestClock::new(), Rc::default(), |_, options| {
            options.registry = SourceRegistry::new(sources);
            if !is_start_real {
                options.open_tools.start = Box::new(move |program, _, _| {
                    started.lock().unwrap().push(program.to_owned());
                    Ok(())
                });
            }
        })
        .await;
        Self { world, registry, starts }
    }

    /// The one row, which is in the second profile.
    async fn row(&self) -> Value {
        let rows = self.world.client.get("/api/dashboard").await.json()["threads"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 1);
        rows[0].clone()
    }

    async fn post(&self, row: &Value, action: &str) -> (u16, Value) {
        self.world.post(&route(row["id"].as_str().unwrap(), action), &json!({})).await
    }

    /// Changes the second profile in the file, behind the back of the registry.
    fn edit(&self, name: &str, value: Value) {
        let mut stored = self.stored();
        stored["sources"].as_array_mut().unwrap().iter_mut().find(|source| source["builtin"] != true).unwrap()[name] =
            value;
        fs::write(self.registry.config_path(), stored.to_string()).unwrap();
    }

    fn stored(&self) -> Value {
        js::parse(&fs::read_to_string(self.registry.config_path()).unwrap()).unwrap()
    }

    async fn status(&self) -> Value {
        let sources = self.world.client.get("/api/sources").await.json();
        sources["sources"].as_array().unwrap().last().unwrap()["status"].clone()
    }

    fn start_count(&self) -> usize {
        self.starts.lock().unwrap().len()
    }
}

/// `app-sources.test.mjs` 576
#[test]
fn source_spawn_errors_and_missing_launchers_preserve_asb_unread_attention() {
    run(async {
        let profiles = Profiles::new(true).await;
        let row = profiles.row().await;
        assert_eq!(profiles.post(&row, "mark-unread").await.0, 200);
        let home = &profiles.world.home;
        let manual = || {
            let state = js::parse(&home.read(".local/state/asb/pending.json")).unwrap();
            state["records"][row["id"].as_str().unwrap()]["manual"].as_i64().unwrap()
        };
        home.put(&format!("<home>/{LAUNCHER}"), "#!<home>/missing-interpreter\n", NOW, 0o755);
        let failed = |reply: (u16, Value), text: &str| {
            assert_eq!(reply.0, 500);
            assert!(reply.1["detail"].as_str().unwrap().contains(text), "{}", reply.1);
        };
        failed(profiles.post(&row, "open").await, "ENOENT");
        assert!(manual() > 0);
        home.remove(&format!("<home>/{LAUNCHER}"));
        failed(profiles.post(&row, "open").await, "existing executable");
        assert!(manual() > 0);
        assert_eq!(profiles.row().await["unread"], true);
        profiles.world.stop().await;
    });
}

/// `app-sources.test.mjs` 603. The bodies that the route refuses have their tests in `part_server/settings.rs`.
#[test]
fn a_new_profile_has_a_watch_at_once_and_its_removal_closes_all_its_watches_and_its_rows() {
    run(async {
        let home = Home::new();
        home.put(&format!("<home>/{LAUNCHER}"), "#!/bin/sh\nexit 0\n", NOW, 0o755);
        for folder in [".codex", "second"] {
            home.folder(&format!("<home>/{folder}/sessions"), 0o755);
            let row = codex_row(UUID, "", "Made up", "vscode", NOW - 1_000);
            home.sql(&format!("<home>/{folder}/state_5.sqlite"), &format!("{CODEX_TABLE}{row}"));
        }
        let (watch, starts) = (Rc::<KeptWatch>::default(), Arc::<Mutex<Vec<String>>>::default());
        let (kept, started) = (watch.clone(), starts.clone());
        let world = World::of(home, TestClock::new(), Rc::default(), |_, options| {
            options.watch = kept;
            options.open_tools.start = Box::new(move |program, _, _| {
                started.lock().unwrap().push(program.to_owned());
                Ok(())
            });
        })
        .await;
        let second = world.home.at("second");
        let watched = || watch.1.borrow().iter().filter(|path| path.starts_with(&second)).cloned().collect::<Vec<_>>();
        let mut source = json!({ "provider": "codex", "label": "App second", "dataDir": second, "launcher": world.home.at(LAUNCHER),
            "enabled": true });
        let save = async |source: &Value| {
            let (status, reply) = world.post("/api/sources", &json!({ "source": source })).await;
            assert_eq!(status, 200, "{reply}");
            let sources = reply["sources"].as_array().unwrap();
            sources.iter().find(|source| source["builtin"] != true).unwrap().clone()
        };
        let list = async || world.client.get("/api/dashboard").await.json()["threads"].as_array().unwrap().clone();
        // The first scan of the engine has its own walk of the folders, and a save during this walk starts no second one.
        list().await;
        assert_eq!(watched(), [""; 0]);
        let added = save(&source).await;
        let names = ["sessionCount", "status", "sourceNumber", "sourceCount", "showMarker"];
        assert_eq!(names.map(|name| added[name].clone()), [json!(1), json!("ready"), json!(2), json!(2), json!(true)]);
        assert!(watched().contains(&second), "{:?}", watched());

        let row_id = format!("{}:{UUID}", added["id"].as_str().unwrap());
        source["id"] = added["id"].clone();
        (source["color"], source["showMarker"]) = ("#404040".into(), false.into());
        assert_eq!(save(&source).await["showMarker"], false);
        let rows = list().await;
        let (own, mut hidden) = (find(&rows, UUID), find(&rows, &row_id));
        let marker = |row: &Value| json!([row["sourceId"], row["sourceColor"], row["sourceShowMarker"]]);
        assert_eq!(marker(&hidden), json!([added["id"], "#404040", false]));
        assert_eq!((&own["sourceId"], &own["sourceShowMarker"]), (&json!("codex"), &json!(true)));
        source["showMarker"] = true.into();
        save(&source).await;
        hidden["sourceShowMarker"] = true.into();
        assert_eq!(find(&list().await, &row_id), hidden, "only the marker changes");

        assert_eq!(world.post(&route(&row_id, "open"), &json!({})).await.0, 200);
        assert_eq!(*starts.lock().unwrap(), [world.home.at(LAUNCHER)]);
        let remove = format!("/api/sources/{}/remove", added["id"].as_str().unwrap());
        assert_eq!(world.post("/api/sources/codex/remove", &json!({})).await.0, 400);
        assert_eq!(world.post(&remove, &json!({ "force": true })).await.0, 400);
        assert!(!watched().is_empty());
        assert_eq!(world.post(&remove, &json!({})).await.0, 200);
        assert_eq!(world.post(&route(&row_id, "open"), &json!({})).await.0, 404);
        assert_eq!(watched(), [""; 0]);
        world.stop().await;
    });
}

/// `app-sources.test.mjs` 710
#[test]
fn external_registry_edits_have_a_polling_fallback_and_stale_rows_cannot_open_in_a_changed_store() {
    run(async {
        let profiles = Profiles::new(false).await;
        let row = profiles.row().await;
        profiles.edit("dataDir", profiles.world.home.at("changed").into());
        assert_eq!(profiles.post(&row, "open").await.0, 500);
        assert_eq!(profiles.start_count(), 0);
        profiles.world.clock.add(5_001);
        assert_eq!(profiles.post(&row, "open").await.0, 200);
        assert_eq!(profiles.start_count(), 1);
        profiles.edit("enabled", false.into());
        profiles.world.clock.add(5_001);
        assert_eq!(profiles.world.client.get("/api/dashboard").await.json()["threads"], json!([]));
        assert_eq!(profiles.status().await, "disabled");
        profiles.world.stop().await;
    });
}

/// `app-sources.test.mjs` 780
#[test]
fn an_extra_profile_without_a_launcher_retains_its_rows_but_cannot_use_the_default_url_handler() {
    run(async {
        let profiles = Profiles::new(false).await;
        let row = profiles.row().await;
        profiles.edit("launcher", "".into());
        assert_eq!(profiles.post(&row, "open").await.0, 500);
        let row = profiles.world.row(row["id"].as_str().unwrap()).await;
        assert_eq!(row["canOpen"], false);
        assert_eq!(profiles.status().await, "error");
        assert_eq!(profiles.post(&row, "open").await.0, 500);
        assert_eq!(profiles.start_count(), 0);

        let extra = profiles.stored()["sources"].as_array().unwrap().last().unwrap().clone();
        let update = |launcher: &str, is_enabled: bool| {
            let mut edit = extra.clone();
            edit.as_object_mut().unwrap().shift_remove("builtin");
            edit["launcher"] = launcher.into();
            edit["enabled"] = is_enabled.into();
            profiles.registry.update(&edit.into(), None).map_err(|error| match error {
                SourceError::Invalid(message) => message,
                other => panic!("{other}"),
            })
        };
        let launcher = profiles.world.home.at(LAUNCHER);
        update("", false).unwrap();
        assert!(!profiles.registry.read().last().unwrap().is_enabled());
        assert!(update("", true).unwrap_err().contains("own installed app launcher"));
        update(&launcher, true).unwrap();
        fs::remove_file(&launcher).unwrap();
        update(&launcher, false).unwrap();
        assert!(update(&launcher, true).unwrap_err().contains("existing executable"));
        profiles.world.stop().await;
    });
}

/// `asb-agent.test.mjs` 373: the half of the engine. `asb/tests/agent/commands.rs` has the command.
#[test]
fn a_save_during_the_scan_of_another_save_gives_each_client_its_own_revision() {
    run(async {
        let (is_held, is_waiting) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let world = World::new(&[], |_, options| {
            let (load, held, waiting) = (options.load_rows.take().unwrap(), is_held.clone(), is_waiting.clone());
            options.load_rows = Some(Rc::new(move || {
                let (load, held, waiting) = (load.clone(), held.clone(), waiting.clone());
                Box::pin(async move {
                    while held.get() {
                        waiting.set(true);
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    load().await
                })
            }));
        })
        .await;
        let client = world.client;
        let save = |revision: &str, label: &str| {
            let codex = world.board_sources().iter().find(|source| source.id() == "codex").unwrap().to_json();
            let mut codex = codex.to_value();
            codex.as_object_mut().unwrap().shift_remove("builtin");
            codex["label"] = label.into();
            let (revision, body) = (format!("\"{revision}\""), json!({ "source": codex }).to_string());
            tokio::task::spawn_local(async move {
                client.send("POST", "/api/sources", &[("if-match", &*revision)], Some(&body)).await
            })
        };
        let before = client.get("/api/sources").await.json();
        is_held.set(true);
        let first = save(before["revision"].as_str().unwrap(), "First");
        until("the scan of the first save", || is_waiting.get()).await;
        let first_revision = app_sources_revision(&world.board_sources());
        let second = save(&first_revision, "Second");
        let label = || world.board_sources().iter().find(|source| source.id() == "codex").unwrap().label().to_owned();
        until("the second save", || label() == "Second").await;
        let second_revision = app_sources_revision(&world.board_sources());
        assert!(!first.is_finished() && !second.is_finished());
        is_held.set(false);
        assert_ne!(first_revision, second_revision);
        for (reply, saved) in [(first, &first_revision), (second, &second_revision)] {
            let answer = reply.await.unwrap();
            let reply = answer.json();
            assert_eq!((answer.status, &reply["savedRevision"]), (200, &json!(saved)), "{reply}");
            assert_eq!(reply["revision"], json!(second_revision));
        }
        assert_eq!(label(), "Second");
        world.stop().await;
    });
}

/// Keeps what the board does at an event of each watched folder, and the watches that are open.
#[derive(Default)]
struct KeptWatch(RefCell<HashMap<String, OnEvent>>, Rc<RefCell<Vec<String>>>);

/// Takes its folder out of the open watches at its end.
struct OpenWatch(String, Rc<RefCell<Vec<String>>>);

impl Drop for OpenWatch {
    fn drop(&mut self) {
        let mut open = self.1.borrow_mut();
        let place = open.iter().position(|path| *path == self.0).unwrap();
        open.remove(place);
    }
}

impl FileWatch for KeptWatch {
    fn watch(&self, path: &str, _: bool, on_event: OnEvent) -> io::Result<Watch> {
        self.0.borrow_mut().insert(path.to_owned(), on_event);
        self.1.borrow_mut().push(path.to_owned());
        Ok(Box::new(OpenWatch(path.to_owned(), self.1.clone())))
    }
}

/// The bytes of a file in shared memory: after the first write, a write changes no time of the file.
#[allow(unsafe_code)]
fn shared_bytes(file: &str) -> &'static mut [u8] {
    use std::os::fd::AsRawFd as _;
    let file = File::options().read(true).write(true).open(file).unwrap();
    let size = file.metadata().unwrap().len() as usize;
    let access = libc::PROT_READ | libc::PROT_WRITE;
    // The map is of the whole file, which keeps its size, and stays until the test program ends.
    unsafe {
        let start = libc::mmap(std::ptr::null_mut(), size, access, libc::MAP_SHARED, file.as_raw_fd(), 0);
        assert_ne!(start, libc::MAP_FAILED, "{}", io::Error::last_os_error());
        std::slice::from_raw_parts_mut(start.cast(), size)
    }
}

/// `asb-data-performance.test.mjs` 191
#[test]
fn backend_source_events_invalidate_codex_and_claude_metadata_with_identical_file_stats() {
    run(async {
        let home = Home::new();
        let row = codex_row(UUID, "", "Made up", "vscode", NOW - 1_000);
        home.sql("<home>/.codex/state_5.sqlite", &format!("{CODEX_TABLE}{row}"));
        let session =
            json!({ "sessionId": "local_1", "title": "Task 1", "createdAt": NOW - 1_000, "lastActivityAt": NOW });
        let index = json!({ "id": UUID, "thread_name": "Task 1" });
        let sessions = home.at(".config/Claude/claude-code-sessions");
        // The watched folder, the name in the event, and the text of each file.
        let files = [(home.at(".codex"), "session_index.jsonl", index), (sessions, "a/b/local_1.json", session)];
        let maps = files.each_ref().map(|(folder, name, text)| {
            let file = format!("{folder}/{name}");
            home.put(&file, &text.to_string(), NOW, 0o600);
            let bytes = shared_bytes(&file);
            let digit = bytes.windows(6).position(|part| part == b"Task 1").unwrap() + 5;
            // The write that can change the times.
            bytes[digit] = b'1';
            (file, &mut bytes[digit])
        });
        let watch = Rc::<KeptWatch>::default();
        let kept = watch.clone();
        let world = World::of(home, TestClock::new(), Rc::default(), |_, options| options.watch = kept).await;
        until("the watches", || files.iter().all(|(folder, ..)| watch.0.borrow().contains_key(folder))).await;
        let titles = async || {
            let rows = world.scan().await;
            [UUID, "claude-desktop-code:local_1"].map(|id| find(&rows, id)["title"].as_str().unwrap().to_owned())
        };
        assert_eq!(titles().await, ["Task 1", "Task 1"]);
        let mut digits = Vec::new();
        for (file, digit) in maps {
            let before = asb_core::data_cache::path_signature(&file).unwrap();
            *digit = b'2';
            assert!(fs::read_to_string(&file).unwrap().contains("Task 2"));
            assert_eq!(asb_core::data_cache::path_signature(&file).unwrap(), before);
            digits.push(digit);
        }
        assert_eq!(titles().await, ["Task 1", "Task 1"], "no read tells the change");
        for ((folder, name, _), wanted) in files.iter().zip([["Task 2", "Task 1"], ["Task 2", "Task 2"]]) {
            let on_event = watch.0.borrow()[folder].clone();
            on_event(WatchEvent::Change(Some((*name).to_owned())));
            assert_eq!(titles().await, wanted);
        }
        // A saved source tells no file, so each reader reads all again.
        for digit in &mut digits {
            **digit = b'3';
        }
        assert_eq!(titles().await, ["Task 2", "Task 2"]);
        let sources = world.board_sources();
        let agy =
            sources.iter().find(|source| !["codex", "claude-desktop-code"].contains(&source.id().as_str())).unwrap();
        let mut agy = agy.to_json().to_value();
        agy.as_object_mut().unwrap().shift_remove("builtin");
        agy["label"] = "Changed".into();
        let (status, reply) = world.post("/api/sources", &json!({ "source": agy })).await;
        assert_eq!(status, 200, "{reply}");
        assert_eq!(titles().await, ["Task 3", "Task 3"]);
        world.stop().await;
    });
}

/// A made-up `kitty` with a child: the process of agy.
struct Stub {
    kitty: Child,
    agy: u32,
}

impl Stub {
    async fn new(home: &Home) -> Self {
        home.put("<home>/bin/kitty", "#!/bin/sh\n/bin/cat\n:\n", NOW, 0o755);
        let mut command = Command::new(home.at("bin/kitty"));
        command.env_clear().stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        let kitty = asb_core::process::start(&mut command).unwrap();
        let pid = kitty.id();
        let child = || -> Option<u32> {
            let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default();
            children.split(' ').next()?.parse().ok()
        };
        until("the child of kitty", || child().is_some()).await;
        Self { agy: child().unwrap(), kitty }
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        // The child ends with its input.
        drop(self.kitty.stdin.take());
        let _ = self.kitty.wait();
    }
}

/// `antigravity-focus.test.mjs` 168
#[test]
fn the_engine_row_has_can_focus_and_no_kitty_data_opens_through_the_route_and_checks_again_at_the_open() {
    run(async {
        let home = Home::new();
        let mut stub = Stub::new(&home).await;
        let kitty = stub.kitty.id().to_string();
        let listen_on = format!("unix:@kitty-{kitty}-markerlisten");
        let ids = [1, 2].map(|number: u32| format!("{number:08}-a221-41ba-96c9-1c571ac0565b"));
        let start = process_start(stub.agy).unwrap();
        let record = |id: &str| {
            json!({ "conversationId": id, "workspace": home.path(), "state": "done", "stateAtMs": NOW - 1_000, "createdAtMs": NOW - 60_000,
                "agyPid": stub.agy, "agyStartTicks": start })
        };
        let mut focusable = record(&ids[0]);
        focusable["kittyPid"] = (*kitty).into();
        focusable["kittyListenOn"] = (*listen_on).into();
        focusable["kittyWindowId"] = "987654321".into();
        for (id, record) in ids.iter().zip([focusable, record(&ids[1])]) {
            home.put(&format!("<home>/.local/state/asb/agy/{id}.json"), &record.to_string(), NOW, 0o600);
        }
        let calls = Arc::<Mutex<Vec<String>>>::default();
        let seen = calls.clone();
        let world = World::of(home, TestClock::new(), Rc::default(), |_, options| {
            options.open_tools.kitty_tools.proc_dir = "/proc".into();
            options.open_tools.agy_kitty = Arc::new(move |args| {
                seen.lock().unwrap().push(args.join(" "));
                Ok(String::new())
            });
        })
        .await;
        for query in ["", "?text=1", "?force=1&text=1"] {
            let answer = world.client.get(&format!("/api/dashboard{query}")).await;
            for hidden in ["987654321", "markerlisten", &format!("\"{kitty}\""), "\"kitty"] {
                assert!(!answer.body.contains(hidden), "{query} {hidden}");
            }
            let rows = answer.json()["threads"].as_array().unwrap().clone();
            let row = |id: &str| find(&rows, &format!("agy:{id}"));
            let (first, second) = (row(&ids[0]), row(&ids[1]));
            assert_eq!(
                [&first["canFocus"], &first["canOpen"], &first["appDeepLink"]],
                [&json!(true), &json!(true), &json!("")]
            );
            assert_eq!((second.get("canFocus"), &second["canOpen"]), (None, &json!(false)));
        }
        let open = async |id: &str| world.post(&route(&format!("agy:{id}"), "open"), &json!({})).await;
        let (status, reply) = open(&ids[0]).await;
        assert_eq!((status, &reply["method"]), (200, &json!("antigravity-kitty-focus")));
        let start = format!("@ --to {listen_on}");
        let wanted = [format!("{start} focus-window --match id:987654321"), format!("{start} ls")];
        assert_eq!(*calls.lock().unwrap(), wanted);
        let (status, reply) = open(&ids[1]).await;
        assert_eq!((status, &reply["detail"]), (500, &json!("This session cannot open from ASB.")));
        // agy ends after the list: the open checks again and runs nothing.
        calls.lock().unwrap().clear();
        drop(stub.kitty.stdin.take());
        until("the end of agy", || process_start(stub.agy).is_none()).await;
        let (status, reply) = open(&ids[0]).await;
        assert_eq!((status, &reply["detail"]), (500, &json!(AGY_FOCUS_ERROR)));
        assert!(calls.lock().unwrap().is_empty());
        world.stop().await;
    });
}

/// `opencode-rune.test.mjs` 348. The cache of 60 s has its test in `asb-core` (`opencode_rune.rs`).
#[test]
fn the_load_gives_rows_the_found_scheme_only_for_local_opencode_rows_with_one_lookup_in_each_scan() {
    run(async {
        let home = Home::new();
        let database = "<home>/.local/share/opencode/opencode.db";
        let session = format!(
            "insert into session_v2 (id, slug, directory, title, time_created, time_updated, time_idle) \
             values ('ses_abc', 'quiet-moth', '/work', 'Made up', {NOW}, {NOW}, {NOW});"
        );
        home.sql(database, &format!("{OPENCODE_TABLES}{session}"));
        let lookups = Arc::new(AtomicI64::new(0));
        let count = lookups.clone();
        let world = World::of(home, TestClock::new(), Rc::default(), |_, options| {
            options.load_tools.find_rune = Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                Some("opencode-rune-dev")
            });
        })
        .await;
        // The first scan of the engine ends.
        world.scan().await;
        lookups.store(0, Ordering::SeqCst);
        for scans in 1..=2 {
            let row = world.scan().await.remove(0);
            assert_eq!([&row["canOpen"], &row["opensInRune"]], [true, true]);
            assert_eq!(lookups.load(Ordering::SeqCst), scans);
        }
        world.home.sql(database, "delete from session_v2;");
        assert_eq!(world.scan().await, [] as [Value; 0]);
        assert_eq!(lookups.load(Ordering::SeqCst), 2);
        world.stop().await;
    });
}
