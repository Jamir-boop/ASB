//! `dashboard-trusted-scans.test.mjs` through the snapshot, with the readers of the engine and real session files. The readers alone are in
//! `part_rows/trusted_scans.rs`. The baseline counts the reads of files; here an edit that no watch reported proves that a scan did not read its file.

use asb_engine::snapshot::SERVICE_SAFETY_SCAN_MS;
use std::io::Write as _;
#[cfg(unix)]
use std::process::{Command, Stdio};

use asb_core::activity::messages::Machine;
use asb_core::claude::remote::ClaudeSources;
use asb_core::codex::rows::CodexReader;
use asb_core::path::{basename, dirname};
use asb_core::process::RunError;
#[cfg(unix)]
use asb_core::process::process_start;
use asb_core::sources::AppSource;
use asb_engine::load::{LoadInput, LoadTools, Loader, OpenApprovals, Readers};
use asb_engine::watch_paths::{WatchOptions, source_watch_paths};
use rusqlite::Connection;
use tempfile::TempDir;

use super::world::{Engine, World, ready, timers_of};
use super::*;
use crate::support::at;

fn uuid(number: usize) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

fn local(number: usize) -> String {
    format!("local_{}", uuid(number))
}

fn iso(at_ms: i64) -> String {
    js::to_iso_string(at_ms as f64).unwrap()
}

fn append(file: &str, record: &Value) {
    fs::create_dir_all(dirname(file)).unwrap();
    let mut file = fs::File::options().create(true).append(true).open(file).unwrap();
    writeln!(file, "{record}").unwrap();
}

fn codex_event(at_ms: i64, kind: &str) -> Value {
    json!({ "type": "event_msg", "timestamp": iso(at_ms), "payload": { "type": kind } })
}

fn prompt(at_ms: i64) -> Value {
    json!({ "type": "user", "timestamp": iso(at_ms), "entrypoint": "cli", "message": { "role": "user", "content": "Made-up task" } })
}

#[derive(Clone, Copy)]
struct Setup {
    codex: usize,
    claude: usize,
    is_service: bool,
    is_covered: bool,
    /// The first time after the start at which a row can change with no file change.
    status_after_ms: i64,
}

const SERVICE: Setup = Setup { codex: 3, claude: 3, is_service: true, is_covered: true, status_after_ms: i64::MAX };

/// Sessions of Codex and of Claude that have ended, and the engine that shows them.
struct Sessions {
    folder: TempDir,
    engine: Engine,
    has_fault: Rc<Cell<bool>>,
}

impl Sessions {
    async fn new(setup: Setup) -> Self {
        Self::with(setup, |_| {}).await
    }

    /// `change` gets the home before the first scan.
    async fn with(setup: Setup, change: impl FnOnce(&str)) -> Self {
        let folder = TempDir::new().unwrap();
        let home = folder.path().to_str().unwrap().to_owned();
        let database = at(&home, "codex/state_5.sqlite");
        fs::create_dir_all(at(&home, "codex/sessions")).unwrap();
        fs::create_dir_all(at(&home, "projects/project")).unwrap();
        fs::create_dir_all(at(&home, "app/claude-code-sessions")).unwrap();
        let database = Connection::open(database).unwrap();
        database
            .execute_batch("create table threads (id text primary key, rollout_path text, title text, cwd text, created_at integer, updated_at integer, archived integer)")
            .unwrap();
        for number in 0..setup.codex {
            let rollout = rollout(&home, number);
            append(&rollout, &codex_event(NOW, "task_complete"));
            let values = (format!("codex-{number}"), rollout, format!("Task {number}"), NOW / 1_000);
            let insert = "insert into threads values (?1, ?2, ?3, '/made-up/project', ?4, ?4, 0)";
            database.execute(insert, values).unwrap();
        }
        drop(database);
        for number in 0..setup.claude {
            append(&transcript(&home, number), &prompt(NOW));
            append(
                &transcript(&home, number),
                &json!({ "type": "result", "timestamp": iso(NOW), "subtype": "success" }),
            );
            let session = json!({ "sessionId": local(number), "cliSessionId": uuid(number), "title": format!("Task {number}"),
                "cwd": "/made-up/project", "createdAt": NOW, "lastActivityAt": NOW });
            append(&metadata(&home, number), &session);
        }
        change(&home);
        let world = World::default();
        ["codex/sessions", "projects/project", "app/claude-code-sessions", "sessions"]
            .iter()
            .for_each(|part| world.make(&at(&home, part)));
        let source = |provider: &str, part: &str| {
            AppSource::from_fields(&json!({ "id": provider, "provider": provider, "label": provider, "enabled": true,
                "builtin": true, "dataDir": at(&home, part), "projectsDir": at(&home, "projects") }))
        };
        let sources = [source("codex", "codex"), source("claude-desktop-code", "app")];
        let claude = ClaudeSources::default();
        let env = Env::new();
        let paths = {
            let options = WatchOptions {
                config_path: "",
                home: &home,
                env: &env,
                platform: Platform::Linux,
                remote: &claude.remote,
            };
            let paths = source_watch_paths(&sources, &options).into_iter().map(WatchedPath::from);
            if setup.is_covered { paths.collect() } else { Vec::new() }
        };
        let tools = LoadTools {
            home: home.clone(),
            env: env.clone(),
            platform: Platform::Linux,
            proc_dir: at(&home, "no-proc"),
            kitty: Arc::new(|_| Err(RunError::default())),
            find_rune: Arc::new(|| None),
            find_programs: Arc::new(|| Ok(None)),
        };
        let readers = Readers::system(Arc::new(CodexReader::default()), &claude, &home, &env);
        let loader = Rc::new(Loader::new(readers, tools));
        let invalidated = loader.clone();
        let has_fault = Rc::<Cell<bool>>::default();
        let fault = has_fault.clone();
        let load = move |now_ms: i64, scans: SourceScans| -> LocalFuture<Result<Board, LoadError>> {
            if fault.take() {
                return ready(Err(LoadError::new("Made-up scan failure")));
            }
            let (loader, sources) = (loader.clone(), sources.clone());
            Box::pin(async move {
                let machine = Machine { machine_id: String::new(), name: "Made-up".to_owned() };
                let SourceScans { codex: codex_watch, claude: other_watch } = scans;
                let input = LoadInput { sources: &sources, machine: &machine, codex_watch, other_watch, now_ms };
                let mut board = loader.load(input, OpenApprovals::default).await?;
                if setup.status_after_ms != i64::MAX {
                    let status_at_ms = NOW + setup.status_after_ms;
                    board.hidden.next_status_check_at_ms =
                        if now_ms < status_at_ms { status_at_ms as f64 } else { f64::INFINITY };
                }
                Ok(board)
            })
        };
        let engine = Engine::new(world, paths, load, |options| {
            options.is_service = setup.is_service;
            options.source_changed = Box::new(move |source, change| invalidated.readers.invalidate(source, change));
        });
        let sessions = Self { folder, engine: engine.start().await, has_fault };
        sessions.engine.snapshot.load(true).await.unwrap();
        sessions
    }

    fn home(&self) -> &str {
        self.folder.path().to_str().unwrap()
    }

    fn rollout(&self, number: usize) -> String {
        rollout(self.home(), number)
    }

    fn transcript(&self, number: usize) -> String {
        transcript(self.home(), number)
    }

    fn codex_edit(&self, number: usize, kind: &str) {
        append(&self.rollout(number), &codex_event(self.engine.clock.now(), kind));
    }

    fn claude_edit(&self, number: usize) {
        append(&self.transcript(number), &prompt(self.engine.clock.now()));
    }

    fn emit(&self, file: &str) {
        self.engine.world.change(dirname(file), basename(file));
    }

    /// A scan after a change of a member row only.
    async fn scan(&self) {
        self.engine.snapshot.invalidate("peer-sessions", Invalidation::SOFT);
        self.engine.load().await;
    }

    /// The states of the first session of Codex and of Claude in the cached board.
    fn states(&self) -> [String; 2] {
        ["codex-0", &local(0)].map(|id| self.state(id))
    }

    fn state(&self, id: &str) -> String {
        let board = self.engine.snapshot.cached().unwrap();
        let board = board.borrow();
        let row = board.threads.iter().find(|row| row.text(key::EXTERNAL_ID) == id);
        row.unwrap_or_else(|| panic!("no row {id}")).text(key::STATE).to_owned()
    }

    fn last_full(&self) -> [bool; 2] {
        self.engine.scans.borrow().last().unwrap().full
    }

    /// The time goes on with no timer: the clock of the engine is a wall clock.
    fn wait(&self, ms: i64) {
        self.engine.clock.add(ms);
    }

    /// The timers run, and a scan or a check that one of them started ends.
    async fn time(&self, ms: i64) {
        self.engine.time(ms).await;
        // It waits for the threads that read the files.
        settle_files().await;
    }
}

fn rollout(home: &str, number: usize) -> String {
    at(home, &format!("codex/sessions/rollout-{number}.jsonl"))
}

fn transcript(home: &str, number: usize) -> String {
    at(home, &format!("projects/project/{}.jsonl", uuid(number)))
}

fn metadata(home: &str, number: usize) -> String {
    at(home, &format!("app/claude-code-sessions/{}.json", local(number)))
}

#[test]
fn trusted_no_file_scans_miss_an_unreported_edit_only_until_the_service_full_scan_deadline() {
    run(async {
        let sessions = Sessions::new(SERVICE).await;
        sessions.wait(3_000);
        sessions.scan().await;
        assert_eq!(sessions.last_full(), [false, false]);
        sessions.codex_edit(0, "task_started");
        sessions.claude_edit(0);
        sessions.wait(3_000);
        sessions.scan().await;
        assert_eq!(sessions.states(), ["idle", "idle"]);
        // At rest the deadline is 5 min.
        sessions.wait(294_000);
        sessions.engine.load().await;
        assert_eq!(
            (sessions.states(), sessions.last_full()),
            (["working", "working"].map(str::to_owned), [true, true])
        );

        let expiring = Sessions::new(Setup { status_after_ms: 299_000, ..SERVICE }).await;
        let scans = expiring.engine.loads();
        expiring.time(299_000).await;
        assert_eq!((expiring.engine.loads(), expiring.last_full()), (scans + 1, [false, false]));
        // A status scan does not delay the safety scan.
        expiring.time(1_000).await;
        let last = expiring.engine.scans.borrow().last().cloned().unwrap();
        assert_eq!((expiring.engine.loads(), last.at_ms, last.full), (scans + 2, 300_000, [true, true]));
    });
}

#[test]
fn a_lost_append_of_an_active_rollout_is_found_by_the_30_s_source_check_without_a_full_scan() {
    run(async {
        let sessions = Sessions::new(SERVICE).await;
        sessions.wait(3_000);
        sessions.codex_edit(0, "task_started");
        sessions.emit(&sessions.rollout(0));
        sessions.engine.load().await;
        assert_eq!(sessions.state("codex-0"), "working");
        sessions.codex_edit(0, "task_complete");
        sessions.time(29_999).await;
        assert_eq!(sessions.state("codex-0"), "working");
        sessions.time(1).await;
        assert_eq!((&*sessions.state("codex-0"), sessions.last_full()), ("idle", [false, false]));
    });
}

#[test]
fn a_waiting_rollout_with_a_lost_append_is_checked_without_a_working_row() {
    run(async {
        let sessions = Sessions::new(SERVICE).await;
        sessions.wait(3_000);
        sessions.codex_edit(0, "task_started");
        let question = json!({ "type": "function_call", "name": "request_user_input", "call_id": "question",
            "arguments": r#"{"questions":[{"id":"one"}]}"# });
        let question = json!({ "type": "response_item", "timestamp": iso(NOW + 3_000), "payload": question });
        append(&sessions.rollout(0), &question);
        sessions.emit(&sessions.rollout(0));
        sessions.engine.load().await;
        assert_eq!(sessions.state("codex-0"), "waiting");
        sessions.wait(1_000);
        sessions.codex_edit(0, "task_complete");
        sessions.time(SERVICE_SAFETY_SCAN_MS as i64).await;
        assert_eq!(sessions.state("codex-0"), "idle");
    });
}

/// Unix only: spawns `sleep` and reads `/proc/<pid>/stat` via `process_start`.
#[cfg(unix)]
#[test]
fn an_ended_registry_process_with_no_file_event_makes_its_cli_card_leave_working_within_30_s() {
    run(async {
        let mut command = Command::new("sleep");
        let mut child = asb_core::process::start(command.arg("30").stdout(Stdio::null())).unwrap();
        let record = json!({ "pid": child.id(), "procStart": process_start(child.id()).unwrap(), "name": "Made-up CLI",
            "sessionId": uuid(0), "entrypoint": "cli" });
        let record_name = format!("sessions/{}.json", child.id());
        let change = |home: &str| {
            fs::remove_file(metadata(home, 0)).unwrap();
            fs::write(transcript(home, 0), format!("{}\n", prompt(NOW - 60_000))).unwrap();
            append(&format!("{home}/{record_name}"), &record);
        };
        let sessions = Sessions::with(Setup { codex: 0, claude: 1, ..SERVICE }, change).await;
        assert_eq!(sessions.state(&uuid(0)), "working");
        child.kill().unwrap();
        child.wait().unwrap();
        sessions.time(SERVICE_SAFETY_SCAN_MS as i64).await;
        assert_eq!(sessions.state(&uuid(0)), "unknown");
        let board = sessions.engine.snapshot.cached().unwrap();
        assert_eq!(board.borrow().threads[0].text(key::REASON), "The Claude Code process ended during a task.");
    });
}

#[test]
fn unknown_hints_coverage_loss_hard_invalidation_force_and_desktop_deadlines_give_full_scans() {
    run(async {
        let sessions = Sessions::new(SERVICE).await;
        let folder = at(sessions.home(), "codex/sessions");
        sessions.wait(3_000);
        sessions.scan().await;
        assert_eq!(sessions.last_full(), [false, false]);
        sessions.engine.world.on_event(&folder)(WatchEvent::Change(None));
        sessions.engine.load().await;
        assert_eq!(sessions.last_full(), [true, false]);
        sessions.engine.snapshot.invalidate("sources-change", Invalidation::HARD);
        sessions.engine.load().await;
        assert_eq!(sessions.last_full(), [true, true]);
        sessions.scan().await;
        assert_eq!(sessions.last_full(), [false, false]);
        sessions.engine.snapshot.load(true).await.unwrap();
        assert_eq!(sessions.last_full(), [true, true]);
        sessions.engine.world.on_event(&folder)(WatchEvent::Failed);
        sessions.engine.load().await;
        assert_eq!(sessions.last_full(), [true, true]);

        let uncovered = Sessions::new(Setup { is_covered: false, ..SERVICE }).await;
        uncovered.wait(3_000);
        uncovered.scan().await;
        assert_eq!(uncovered.last_full(), [true, true]);

        let desktop = Sessions::new(Setup { is_service: false, ..SERVICE }).await;
        desktop.wait(3_000);
        desktop.scan().await;
        assert_eq!(desktop.last_full(), [false, false]);
        desktop.wait(2_000);
        desktop.engine.load().await;
        assert_eq!(desktop.last_full(), [true, true]);
    });
}

#[test]
fn a_failed_due_full_scan_makes_the_service_poll_wait_for_the_retry_window_then_scan_in_full() {
    run(async {
        let sessions = Sessions::new(SERVICE).await;
        sessions.time(299_000).await;
        // The wall clock is 1 s before the timer of the poll.
        sessions.wait(1_000);
        sessions.has_fault.set(true);
        let error = sessions.engine.snapshot.load(false).await.unwrap_err();
        assert_eq!(error.message, "Made-up scan failure");
        let scans = sessions.engine.loads();
        sessions.time(1_000).await;
        let poll_ms = timers_of(&sessions.engine.snapshot)[2].unwrap();
        assert!((3_990..=4_000).contains(&poll_ms), "the poll waits {poll_ms} ms");
        assert_eq!(sessions.engine.loads(), scans);
        sessions.time(4_000).await;
        assert_eq!((sessions.engine.loads(), sessions.last_full()), (scans + 1, [true, true]));
    });
}

#[test]
fn events_each_second_cannot_move_the_full_scan_deadline_and_rename_hints_read_new_rollouts() {
    run(async {
        let sessions = Sessions::new(SERVICE).await;
        let first_scans = sessions.engine.loads();
        for second in 1..=40 {
            sessions.wait(1_000);
            sessions.codex_edit(0, if second % 2 == 1 { "task_started" } else { "task_complete" });
            sessions.emit(&sessions.rollout(0));
            sessions.engine.load().await;
        }
        // Working rows keep the 5 minute full-scan deadline.
        let scans = sessions.engine.scans.borrow()[first_scans..].to_vec();
        assert!(scans.len() >= 20 && scans.iter().all(|scan| scan.full == [false, false]));
        let database = at(sessions.home(), "codex/state_5.sqlite");
        let sql = |sql: &str, values: &[&str]| {
            let database = Connection::open(&database).unwrap();
            database.execute(sql, rusqlite::params_from_iter(values)).unwrap();
        };
        let insert = "insert into threads values (?1, ?2, 'New task', '/made-up/project', 1792922440, 1792922440, 0)";
        let file = at(sessions.home(), "codex/sessions/rollout-new.jsonl");
        append(&file, &codex_event(sessions.engine.clock.now(), "task_started"));
        sql(insert, &["new", &file]);
        sessions.wait(3_000);
        sessions.engine.world.rename(dirname(&file), basename(&file));
        sessions.engine.load().await;
        assert_eq!((&*sessions.state("new"), sessions.last_full()), ("working", [false, false]));
        // A rollout outside the watched folders is read at each scan.
        let outside = at(sessions.home(), "unwatched.jsonl");
        fs::rename(&file, &outside).unwrap();
        sql("update threads set rollout_path = ?1 where id = 'new'", &[&outside]);
        sessions.wait(3_000);
        sessions.scan().await;
        append(&outside, &codex_event(sessions.engine.clock.now(), "task_complete"));
        sessions.wait(3_000);
        sessions.scan().await;
        assert_eq!((&*sessions.state("new"), sessions.last_full()), ("idle", [false, false]));
        // A hint of a rollout with no row stays until a scan reads the rollout.
        sql("delete from threads where id = ?1", &["codex-1"]);
        sessions.codex_edit(1, "task_started");
        sessions.emit(&sessions.rollout(1));
        sessions.wait(3_000);
        sessions.engine.load().await;
        sql(insert, &["codex-1", &sessions.rollout(1)]);
        sessions.emit(&database);
        sessions.wait(3_000);
        sessions.engine.load().await;
        assert_eq!((&*sessions.state("codex-1"), sessions.last_full()), ("working", [false, false]));
    });
}
