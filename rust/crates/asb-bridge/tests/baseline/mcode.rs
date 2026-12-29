//! Port of `bridge/test/mcode.test.ts` (all 16 tests) and unit tests of `bridge/test/mcode-keeper.test.ts`.
//! Cross-platform pure and Windows-console tests run on both Linux and Windows; Unix-socket binding tests are `#[cfg(unix)]`.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::Path;
use std::rc::Rc;

use asb_bridge::host::{AgyQueue, Delivery, Host as _, Input, WithdrawnInput};
use asb_bridge::keeper::{
    KeeperFile, KeeperIdentity, KeeperOwner, KeeperRead, keeper_env, keeper_parent_schema, mcode_state,
    parse_keeper_parent,
};
use asb_bridge::mcode::{McodeBindConfig, McodeBinding, ended_in_store, run_mcode_server_io, write_wt};
use asb_bridge::terminal_host::screen::{Provider, prompt_zone};
use asb_bridge::terminal_host::{TerminalHost, TerminalHostConfig, WithdrawnReason};
use asb_core::agy::records::{AgyRecord, AgyState};
use asb_core::focus::ProcessIdentity;
use asb_core::js::Lossless;
use asb_core::mcode::console::HelperOutcome;
use asb_core::mcode::live::{mcode_bridge_id, mcode_data_dir, mcode_store_file, read_mcode_wt};
use asb_core::path::join;
use asb_core::platform::{Env, Platform};
use asb_core::process::random_uuid;
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::run;

fn mcode_id(ch: char) -> String {
    format!("mvs_{}", ch.to_string().repeat(32))
}

fn sample_identity() -> KeeperIdentity {
    KeeperIdentity {
        agy_pid: 4100,
        agy_start_ticks: "134085888000000001".into(),
        kitty_pid: None,
        kitty_window_id: None,
        kitty_listen_on: None,
    }
}

fn env_from(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}

fn temp_dir(prefix: &str) -> TempDir {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

fn make_record(id: &str, workspace: &str, identity: &KeeperIdentity) -> AgyRecord {
    AgyRecord {
        conversation_id: id.into(),
        workspace: workspace.into(),
        state: AgyState::Idle,
        state_at_ms: 1.0,
        created_at_ms: 1.0,
        process: Some(ProcessIdentity { pid: identity.agy_pid, start_ticks: identity.agy_start_ticks.clone() }),
        kitty_window_id: identity.kitty_window_id.clone(),
        kitty_pid: identity.kitty_pid.clone(),
        kitty_listen_on: identity.kitty_listen_on.clone(),
        background: false,
        transcript_mtime_path: None,
        event: Some("SessionStart".into()),
        parent_conversation_id: None,
        agent_name: None,
    }
}

// ---------- mcode-keeper.test.ts unit tests ----------

#[test]
fn keeper_permits_only_parent_and_terminal_fields_and_a_small_environment() {
    let session = mcode_id('a');
    let env = env_from(&[("ASB_MCODE_SESSION", &session), ("SECRET", "no"), ("XDG_SECRET", "no")]);
    assert_eq!(keeper_env(&env, Platform::Linux), env_from(&[("ASB_MCODE_SESSION", &session)]));

    // Windows includes Windows-specific keys case-insensitively while preserving key casing.
    let win_env = env_from(&[
        ("SystemRoot", r"C:\Windows"),
        ("localappdata", r"C:\Users\u\AppData\Local"),
        ("SECRET_TOKEN", "drop"),
    ]);
    assert_eq!(
        keeper_env(&win_env, Platform::Windows),
        env_from(&[("SystemRoot", r"C:\Windows"), ("localappdata", r"C:\Users\u\AppData\Local")])
    );

    // mcode_state path on Linux vs Windows.
    assert_eq!(mcode_state(&Env::new(), "/home/u", Platform::Linux), "/home/u/.local/state/asb-bridge/mcode");
    assert_eq!(
        mcode_state(&env_from(&[("LOCALAPPDATA", r"C:\Local")]), r"C:\Users\u", Platform::Windows),
        r"C:\Local\asb\state\asb-bridge\mcode"
    );

    let base = json!({ "agyPid": 123, "agyStartTicks": "456" });
    assert!(parse_keeper_parent(Some(&Lossless::from(base))).is_ok());

    for bad in [
        json!({ "agyPid": -1, "agyStartTicks": "456" }),
        json!({ "agyPid": 1, "agyStartTicks": "456" }),
        json!({ "agyPid": 123, "agyStartTicks": "../" }),
        json!({ "agyPid": 123, "agyStartTicks": "456", "kittyWindowId": "12345678901" }),
        json!({ "agyPid": 123, "agyStartTicks": "456", "kittyListenOn": "tcp:localhost" }),
        json!({ "agyPid": 123, "agyStartTicks": "456", "extra": true }),
    ] {
        let lossless = Lossless::from(bad);
        assert!(keeper_parent_schema().fit(&lossless).is_none());
    }
}

#[cfg(unix)]
#[test]
fn handover_checks_owner_mode_and_start_ticks_before_sigterm_and_preserves_another_keeper() {
    use std::os::unix::fs::PermissionsExt as _;

    run(async {
        let root = temp_dir("asb-keeper-unit-");
        let root_str = root.path().to_str().unwrap();
        let id = KeeperIdentity {
            agy_pid: 123,
            agy_start_ticks: "456".into(),
            kitty_pid: None,
            kitty_window_id: None,
            kitty_listen_on: None,
        };
        let claim_path = join(&[root_str, "keeper-123-456.json"]);
        let start_of: asb_bridge::keeper::StartOfFn = Rc::new(|_| Box::pin(async { Some("42".to_owned()) }));
        let file = KeeperFile::new(root_str, id.clone(), Platform::Linux, Some(Rc::clone(&start_of))).unwrap();
        let signals: Rc<RefCell<Vec<u32>>> = Rc::new(RefCell::new(Vec::new()));
        let make_signal = |path: String, sigs: Rc<RefCell<Vec<u32>>>| -> asb_bridge::keeper::SignalFn {
            Rc::new(move |pid| {
                sigs.borrow_mut().push(pid);
                let _ = fs::remove_file(&path);
                Ok(())
            })
        };

        // 1. Wrong startTicks -> no SIGTERM.
        fs::write(&claim_path, r#"{"pid":456,"startTicks":"43"}"#).unwrap();
        fs::set_permissions(&claim_path, fs::Permissions::from_mode(0o600)).unwrap();
        file.handover(Some(make_signal(claim_path.clone(), Rc::clone(&signals)))).await.unwrap();

        // 2. Wrong mode (0644) -> no SIGTERM.
        fs::write(&claim_path, r#"{"pid":456,"startTicks":"42"}"#).unwrap();
        fs::set_permissions(&claim_path, fs::Permissions::from_mode(0o644)).unwrap();
        file.handover(Some(make_signal(claim_path.clone(), Rc::clone(&signals)))).await.unwrap();

        // 3. Wrong owner UID -> no SIGTERM.
        fs::set_permissions(&claim_path, fs::Permissions::from_mode(0o600)).unwrap();
        let wrong_uid = file.clone().with_expected_uid(rustix::process::getuid().as_raw() + 1);
        wrong_uid.handover(Some(make_signal(claim_path.clone(), Rc::clone(&signals)))).await.unwrap();

        // 4. remove() with mismatched owner preserves the file.
        file.remove(&KeeperOwner { pid: 456, start_ticks: "43".into() }).unwrap();
        assert!(Path::new(&claim_path).exists());
        assert!(signals.borrow().is_empty());

        // 5. Matching owner, mode, and startTicks -> sends SIGTERM.
        file.handover(Some(make_signal(claim_path.clone(), Rc::clone(&signals)))).await.unwrap();
        assert_eq!(*signals.borrow(), vec![456]);

        // 6. Corrupt non-empty file is never replaced by start().
        fs::write(&claim_path, "not-valid-json").unwrap();
        fs::set_permissions(&claim_path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(file.read(), KeeperRead::None);
        file.start("/nonexistent/mcode.js", &Env::new()).await.unwrap();
        assert_eq!(fs::read_to_string(&claim_path).unwrap(), "not-valid-json");
    });
}

// ---------- mcode.test.ts: Windows console host tests (cross-platform) ----------

struct ConsoleHarness {
    host: TerminalHost,
    calls: Rc<RefCell<Vec<(AgyRecord, String)>>>,
    record: Rc<RefCell<AgyRecord>>,
    time: Rc<Cell<f64>>,
}

impl ConsoleHarness {
    fn new(results: Vec<HelperOutcome>) -> Self {
        let id = mcode_id('d');
        let identity = sample_identity();
        let time = Rc::new(Cell::new(1_000_000.0));
        let mut initial = make_record(&id, "/work/demo", &identity);
        initial.event = Some("Stop".into());
        initial.state_at_ms = time.get() - 5_000.0;
        let record = Rc::new(RefCell::new(initial));
        let calls: Rc<RefCell<Vec<(AgyRecord, String)>>> = Rc::new(RefCell::new(Vec::new()));
        let queue = Rc::new(RefCell::new(std::collections::VecDeque::from(results)));

        let rec_read = Rc::clone(&record);
        let calls_in = Rc::clone(&calls);
        let q_in = Rc::clone(&queue);
        let time_now = Rc::clone(&time);
        let host = TerminalHost::new(TerminalHostConfig {
            id,
            pid: std::process::id(),
            state_dir: None,
            mailbox: None,
            read: Rc::new(move || {
                let r = rec_read.borrow().clone();
                Box::pin(async move { Ok(Some(r)) })
            }),
            kitty_delivery: true,
            focus: Rc::new(|_| Box::pin(async { None })),
            exec: Rc::new(|_, _| Box::pin(async { panic!("exec should not be called in console mode") })),
            wait: Rc::new(|_| Box::pin(async {})),
            now: Rc::new(move || time_now.get()),
            provider: Provider::Mcode,
            console_input: Some(Rc::new(move |gate, text| {
                calls_in.borrow_mut().push((gate, text));
                let next = q_in.borrow_mut().pop_front().unwrap_or(HelperOutcome {
                    ok: false,
                    reason: String::new(),
                    typed: false,
                    complete: false,
                    after: None,
                });
                Box::pin(async move { Ok(next) })
            })),
        });
        Self { host, calls, record, time }
    }

    async fn poll(&self) {
        let r = self.record.borrow().clone();
        self.host.poll(Some(r)).await.unwrap();
    }

    fn advance(&self, ms: f64) {
        self.time.set(self.time.get() + ms);
    }

    fn now(&self) -> f64 {
        self.time.get()
    }
}

fn outcome(typed: bool, complete: bool) -> HelperOutcome {
    HelperOutcome { ok: complete, reason: String::new(), typed, complete, after: complete.then(|| "gone".into()) }
}

#[test]
fn windows_refuses_a_message_with_a_newline_or_an_emoji_before_any_typing() {
    run(async {
        let f = ConsoleHarness::new(vec![]);
        for text in ["line one\nline two", "party 🎉"] {
            let err = f
                .host
                .deliver(Delivery {
                    input_id: random_uuid(),
                    text: text.into(),
                    named_message: true,
                    agy_queue: None,
                    phone: true,
                })
                .await
                .unwrap_err();
            assert_eq!(err.to_string(), "MiniMax Code on Windows takes one line of text with no emoji.");
        }
        assert!(f.calls.borrow().is_empty());
    });
}

#[test]
fn windows_types_an_idle_message_once_per_try_waits_10_s_after_no_match_and_enter_needs_proof() {
    run(async {
        let f = ConsoleHarness::new(vec![outcome(false, false), outcome(true, true)]);
        let input_id = random_uuid();
        f.host
            .deliver(Delivery {
                input_id: input_id.clone(),
                text: "hello\tthere".into(),
                named_message: true,
                agy_queue: None,
                phone: true,
            })
            .await
            .unwrap();
        {
            let mut r = f.record.borrow_mut();
            r.state = AgyState::Working;
            r.event = Some("PreInvocation".into());
            r.state_at_ms = f.now() - 5_000.0;
        }
        f.poll().await;
        assert!(f.calls.borrow().is_empty());

        {
            let mut r = f.record.borrow_mut();
            r.state = AgyState::Done;
            r.event = Some("Stop".into());
            r.state_at_ms = f.now() - 5_000.0;
        }
        f.poll().await;
        assert_eq!(f.calls.borrow().iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(), vec!["hello    there"]);
        assert_eq!(f.calls.borrow()[0].0.process.as_ref().unwrap().pid, sample_identity().agy_pid);

        f.poll().await;
        assert_eq!(f.calls.borrow().len(), 1);
        f.advance(10_000.0);
        f.poll().await;
        assert_eq!(f.calls.borrow().len(), 2);

        {
            let mut r = f.record.borrow_mut();
            r.state = AgyState::Working;
            r.event = Some("PreInvocation".into());
            r.state_at_ms = f.now() + 100.0;
        }
        f.poll().await;
        let res = f.host.inputs(vec![]).await.unwrap();
        assert_eq!(res.consumed.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), vec![input_id.as_str()]);
    });
}

#[test]
fn windows_withdraws_unverified_typed_text_and_types_nothing_without_mcode_pid() {
    run(async {
        let f = ConsoleHarness::new(vec![outcome(true, false)]);
        let input_id = random_uuid();
        f.host
            .deliver(Delivery {
                input_id: input_id.clone(),
                text: "hello".into(),
                named_message: true,
                agy_queue: None,
                phone: true,
            })
            .await
            .unwrap();
        f.poll().await;
        let res = f.host.inputs(vec![]).await.unwrap();
        assert_eq!(
            res.withdrawn,
            vec![WithdrawnInput {
                input: Input { id: input_id.clone(), client_id: Some(input_id) },
                reason: Some(WithdrawnReason::PasteUnverified.as_str().into()),
            }]
        );

        let g = ConsoleHarness::new(vec![outcome(true, true)]);
        g.record.borrow_mut().process = None;
        g.host
            .deliver(Delivery {
                input_id: random_uuid(),
                text: "hello".into(),
                named_message: true,
                agy_queue: None,
                phone: true,
            })
            .await
            .unwrap();
        g.poll().await;
        assert!(g.calls.borrow().is_empty());
    });
}

#[test]
fn windows_marks_before_console_helper_restores_only_on_no_keys_and_never_retries_uncertain_helper() {
    run(async {
        let id = mcode_id('d');
        let identity = sample_identity();
        let now = Rc::new(Cell::new(10_000.0));
        let mut rec = make_record(&id, "/work/demo", &identity);
        rec.event = Some("Stop".into());
        let marks: Rc<RefCell<Vec<Option<i64>>>> = Rc::new(RefCell::new(Vec::new()));
        let attempts = Rc::new(Cell::new(0usize));

        let rec_c = rec.clone();
        let now_c = Rc::clone(&now);
        let attempts_c = Rc::clone(&attempts);
        let host = TerminalHost::new(TerminalHostConfig {
            id: id.clone(),
            pid: std::process::id(),
            state_dir: None,
            mailbox: None,
            read: Rc::new(move || {
                let r = rec_c.clone();
                Box::pin(async move { Ok(Some(r)) })
            }),
            kitty_delivery: false,
            focus: Rc::new(|_| Box::pin(async { None })),
            exec: Rc::new(|_, _| Box::pin(async { Ok(String::new()) })),
            wait: Rc::new(|_| Box::pin(async {})),
            now: Rc::new(move || now_c.get()),
            provider: Provider::Mcode,
            console_input: Some(Rc::new(move |_, _| {
                let count = attempts_c.get() + 1;
                attempts_c.set(count);
                Box::pin(async move {
                    if count > 1 {
                        return Err(std::io::Error::other("helper interrupted"));
                    }
                    Ok(outcome(false, false))
                })
            })),
        });

        let input = random_uuid();
        let marks_cb = Rc::clone(&marks);
        host.deliver(Delivery {
            input_id: input.clone(),
            text: "test".into(),
            named_message: true,
            agy_queue: Some(AgyQueue {
                created_at: 0,
                expires_at: Some(100_000),
                checkpoint: Rc::new(move |d| {
                    marks_cb.borrow_mut().push(d);
                    Ok(())
                }),
            }),
            phone: false,
        })
        .await
        .unwrap();

        host.poll(Some(rec.clone())).await.unwrap();
        assert_eq!(*marks.borrow(), vec![Some(100_000), None, Some(100_000)]);
        now.set(now.get() + 10_000.0);
        host.poll(Some(rec.clone())).await.unwrap();
        host.poll(Some(rec)).await.unwrap();
        assert_eq!(*marks.borrow(), vec![Some(100_000), None, Some(100_000), None]);
        assert_eq!(attempts.get(), 2);
        let res = host.inputs(vec![input.clone()]).await.unwrap();
        assert_eq!(res.lost, vec![Input { id: input.clone(), client_id: Some(input) }]);
        host.close().await.unwrap();
    });
}

#[test]
fn ended_in_store_returns_false_immediately_when_locked_and_treats_null_updated_at_as_zero() {
    use std::time::{Duration, Instant};

    let root = temp_dir("asb-mcode-store-lock-");
    let db_path = join(&[root.path().to_str().unwrap(), "store.db"]);
    let writer = Connection::open(&db_path).unwrap();
    writer
        .execute_batch(
            "create table local_runtime_sessions (session_id text primary key, status text, updated_at_ms integer);",
        )
        .unwrap();

    let id = mcode_id('f');
    let mut rec = make_record(&id, "/work/demo", &sample_identity());
    rec.state = AgyState::Working;
    rec.state_at_ms = 10_000.0;

    // 1. updated_at_ms = NULL counts as 0: false before 60 s without news, true at >= 60 s.
    writer
        .execute(
            "insert into local_runtime_sessions (session_id, status, updated_at_ms) values (?1, 'aborted', null)",
            [&id],
        )
        .unwrap();
    assert!(!ended_in_store(&db_path, &rec, rec.state_at_ms + 59_999.0));
    assert!(ended_in_store(&db_path, &rec, rec.state_at_ms + 60_000.0));

    // 2. status = NULL is never treated as ended.
    writer.execute("update local_runtime_sessions set status = null where session_id = ?1", [&id]).unwrap();
    assert!(!ended_in_store(&db_path, &rec, rec.state_at_ms + 120_000.0));

    // 3. Holding BEGIN EXCLUSIVE on another connection makes ended_in_store return false in < 1 s (busy_timeout = 0).
    writer
        .execute(
            "update local_runtime_sessions set status = 'aborted', updated_at_ms = 20000 where session_id = ?1",
            [&id],
        )
        .unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    let started = Instant::now();
    let ended = ended_in_store(&db_path, &rec, 25_000.0);
    let elapsed = started.elapsed();
    writer.execute_batch("ROLLBACK;").unwrap();
    assert!(!ended);
    assert!(elapsed < Duration::from_secs(1), "ended_in_store waited too long on locked store: {elapsed:?}");
    assert!(ended_in_store(&db_path, &rec, 25_000.0));
}

// ---------- mcode.test.ts: WT file, UUID v5, resume, and store tests (Unix binding) ----------

#[cfg(unix)]
mod unix_mcode {
    use super::*;
    use asb_bridge::peer::peers;
    use asb_core::path::dirname;

    async fn bind_once(extra: &[(&str, &str)]) -> (TempDir, String) {
        let id = mcode_id('d');
        let identity = sample_identity();
        let root = temp_dir("asb-mcode-wt-");
        let root_str = root.path().to_str().unwrap().to_owned();
        let records_dir = join(&[&root_str, "records"]);
        fs::create_dir_all(&records_dir).unwrap();
        let record = make_record(&id, &root_str, &identity);
        let mut env = env_from(&[
            ("HOME", &root_str),
            ("XDG_RUNTIME_DIR", &root_str),
            ("CLAUDE_CONFIG_DIR", &join(&[&root_str, "claude"])),
        ]);
        for (k, v) in extra {
            env.insert((*k).into(), (*v).into());
        }
        let mut cfg = McodeBindConfig::new(Some(identity.clone()), env, root_str.clone(), Platform::Linux, None);
        cfg.kitty_delivery = false;
        cfg.records_dir = records_dir.clone();
        cfg.read = Rc::new(move || {
            let r = record.clone();
            Box::pin(async move { Ok(vec![r]) })
        });
        let ticks = identity.agy_start_ticks.clone();
        cfg.start_of = Rc::new(move |_| {
            let t = ticks.clone();
            Box::pin(async move { Some(t) })
        });
        let binding = McodeBinding::new(cfg).unwrap();
        binding.tick().await.unwrap();
        binding.close().await.unwrap();
        (root, records_dir)
    }

    #[test]
    fn the_mcode_bridge_saves_the_asb_windows_terminal_window_and_tab_of_its_process_for_the_engine_focus() {
        run(async {
            let id = mcode_id('d');
            let identity = sample_identity();
            let guid = "0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b";
            let (_root, records_dir) =
                bind_once(&[("ASB_MCODE_WT_WINDOW", "asb-mcode-dddddddd"), ("WT_SESSION", guid)]).await;
            let raw: Value =
                serde_json::from_str(&fs::read_to_string(join(&[&records_dir, &format!("{id}.wt.json")])).unwrap())
                    .unwrap();
            assert_eq!(
                raw,
                json!({
                    "agyPid": identity.agy_pid,
                    "agyStartTicks": identity.agy_start_ticks,
                    "wtWindow": "asb-mcode-dddddddd",
                    "wtSession": guid,
                })
            );
            let proc_id = ProcessIdentity { pid: identity.agy_pid, start_ticks: identity.agy_start_ticks };
            let read_back = read_mcode_wt(&records_dir, &id, &proc_id, Platform::Linux).unwrap();
            assert_eq!(read_back.window.as_deref(), Some("asb-mcode-dddddddd"));
            assert_eq!(read_back.session.as_deref(), Some(guid));
        });
    }

    #[test]
    fn the_mcode_bridge_saves_no_wt_file_without_valid_windows_terminal_values() {
        run(async {
            let id = mcode_id('d');
            let (_root, records_dir) =
                bind_once(&[("ASB_MCODE_WT_WINDOW", "asb-pi-dddddddd"), ("WT_SESSION", "made-up")]).await;
            assert!(!Path::new(&join(&[&records_dir, &format!("{id}.wt.json")])).exists());

            // Also verify direct write_wt ignores invalid values.
            write_wt(&records_dir, &id, &sample_identity(), &env_from(&[("WT_SESSION", "nope")]));
            assert!(!Path::new(&join(&[&records_dir, &format!("{id}.wt.json")])).exists());
        });
    }

    #[test]
    fn the_mcode_bridge_registers_under_uuid_v5_and_keeps_mvs_id_in_its_row() {
        run(async {
            let id = mcode_id('d');
            let identity = sample_identity();
            let root = temp_dir("asb-mcode-id-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let config = join(&[&root_str, "claude"]);
            let record = make_record(&id, &root_str, &identity);
            let env = env_from(&[("HOME", &root_str), ("XDG_RUNTIME_DIR", &root_str), ("CLAUDE_CONFIG_DIR", &config)]);
            let mut cfg = McodeBindConfig::new(Some(identity.clone()), env, root_str.clone(), Platform::Linux, None);
            cfg.kitty_delivery = false;
            cfg.records_dir = join(&[&root_str, "records"]);
            cfg.read = Rc::new(move || {
                let r = record.clone();
                Box::pin(async move { Ok(vec![r]) })
            });
            let ticks = identity.agy_start_ticks.clone();
            cfg.start_of = Rc::new(move |_| {
                let t = ticks.clone();
                Box::pin(async move { Some(t) })
            });
            let binding = McodeBinding::new(cfg).unwrap();
            binding.tick().await.unwrap();
            let bridge_id = mcode_bridge_id(&id);
            let bound = binding.current(None).unwrap();
            assert_eq!(bound.bridge.thread_id(), bridge_id);
            let own_peers: Vec<String> = peers(&config)
                .unwrap()
                .into_iter()
                .filter(|p| p.pid == std::process::id())
                .map(|p| p.session_id)
                .collect();
            assert_eq!(own_peers, vec![bridge_id.clone()]);
            let row: Value = serde_json::from_str(
                &fs::read_to_string(join(&[&config, "sessions", &format!("{}.json", std::process::id())])).unwrap(),
            )
            .unwrap();
            assert_eq!(row["mcodeSessionId"], id);
            // Second tick with the same record keeps the exact same receiver instance.
            binding.tick().await.unwrap();
            assert_eq!(binding.current(None).unwrap().instance_id, bound.instance_id);
            binding.close().await.unwrap();
        });
    }

    struct ResumeFixture {
        _root: TempDir,
        root_str: String,
        env: Env,
        records: Rc<RefCell<Vec<AgyRecord>>>,
        binding: McodeBinding,
    }

    impl ResumeFixture {
        fn new(session: &str) -> Self {
            let root = temp_dir("asb-mcode-resume-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let env = env_from(&[
                ("HOME", &root_str),
                ("XDG_RUNTIME_DIR", &root_str),
                ("CLAUDE_CONFIG_DIR", &join(&[&root_str, "claude"])),
                ("ASB_MCODE_SESSION", session),
            ]);
            let records = Rc::new(RefCell::new(Vec::new()));
            let binding = Self::make_binding(&root_str, &env, Rc::clone(&records), std::process::id());
            Self { _root: root, root_str, env, records, binding }
        }

        fn make_binding(root_str: &str, env: &Env, records: Rc<RefCell<Vec<AgyRecord>>>, pid: u32) -> McodeBinding {
            let mut id = sample_identity();
            id.agy_pid = std::process::id();
            let ticks = id.agy_start_ticks.clone();
            let mut cfg = McodeBindConfig::new(Some(id), env.clone(), root_str.to_owned(), Platform::Linux, None);
            cfg.pid = pid;
            cfg.kitty_delivery = false;
            cfg.records_dir = join(&[root_str, "records"]);
            cfg.now = Rc::new(|| 100.0);
            cfg.read = Rc::new(move || {
                let rows = records.borrow().clone();
                Box::pin(async move { Ok(rows) })
            });
            cfg.start_of = Rc::new(move |_| {
                let t = ticks.clone();
                Box::pin(async move { Some(t) })
            });
            McodeBinding::new(cfg).unwrap()
        }

        fn bind_with_pid(&self, pid: u32) -> McodeBinding {
            Self::make_binding(&self.root_str, &self.env, Rc::clone(&self.records), pid)
        }
    }

    fn hook_record(id: &str) -> AgyRecord {
        let mut ident = sample_identity();
        ident.agy_pid = std::process::id();
        let mut r = make_record(id, "/work/demo", &ident);
        r.state = AgyState::Working;
        r.event = Some("PreInvocation".into());
        r.state_at_ms = 101.0;
        r.created_at_ms = 101.0;
        r
    }

    fn runtime_status(bridge: &asb_bridge::bridge::Bridge) -> String {
        let status = bridge.status().unwrap();
        match status.get("runtime").and_then(|r| r.get("status")) {
            Some(Lossless::String(u)) => u.to_string_lossy(),
            other => panic!("unexpected runtime status: {other:?}"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_resumed_mcode_is_idle_before_first_turn_and_same_session_hook_takes_over_in_place() {
        run(async {
            let id = mcode_id('d');
            let f = ResumeFixture::new(&id);
            f.binding.tick().await.unwrap();
            let bound = f.binding.current(None).unwrap();
            assert_eq!(bound.bridge.thread_id(), mcode_bridge_id(&id));
            assert_eq!(runtime_status(&bound.bridge), "idle");
            f.records.borrow_mut().push(hook_record(&id));
            f.binding.tick().await.unwrap();
            assert_eq!(f.binding.current(None).unwrap().instance_id, bound.instance_id);
            assert_eq!(runtime_status(&bound.bridge), "busy");
            f.records.borrow_mut().pop();
            f.binding.tick().await.unwrap();
            assert_eq!(runtime_status(&bound.bridge), "unknown");
            f.binding.close().await.unwrap();
        });
    }

    #[test]
    fn a_newer_session_start_replaces_the_mcode_launch_id() {
        run(async {
            let id = mcode_id('d');
            let f = ResumeFixture::new(&id);
            f.binding.tick().await.unwrap();
            let other = mcode_id('e');
            let mut next = hook_record(&other);
            next.event = Some("SessionStart".into());
            next.state = AgyState::Idle;
            f.records.borrow_mut().push(next);
            f.binding.tick().await.unwrap();
            assert_eq!(f.binding.current(None).unwrap().bridge.thread_id(), mcode_bridge_id(&other));
            f.binding.close().await.unwrap();
        });
    }

    #[test]
    fn mcode_ignores_a_malformed_launch_id() {
        run(async {
            let bad = format!("{}0", mcode_id('d'));
            let f = ResumeFixture::new(&bad);
            f.binding.tick().await.unwrap();
            let err = f.binding.current(None).err().expect("expected waiting error");
            assert!(err.to_string().contains("Waiting"), "{err}");
            f.binding.close().await.unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_nested_mcode_cannot_claim_the_launch_id_of_another_live_receiver() {
        run(async {
            let id = mcode_id('d');
            let f = ResumeFixture::new(&id);
            let nested = f.bind_with_pid(std::process::id() + 1);
            f.binding.tick().await.unwrap();
            assert_eq!(f.binding.current(None).unwrap().bridge.thread_id(), mcode_bridge_id(&id));
            nested.tick().await.unwrap();
            let err = nested.current(None).err().expect("nested should not claim");
            assert!(err.to_string().contains("Waiting"), "{err}");
            nested.close().await.unwrap();
            f.binding.close().await.unwrap();
        });
    }

    struct StoreFixture {
        _root: TempDir,
        file: String,
        at: f64,
        time: Rc<Cell<f64>>,
        record: Rc<RefCell<AgyRecord>>,
        typed: Rc<RefCell<Vec<String>>>,
        binding: McodeBinding,
    }

    impl StoreFixture {
        fn new(extra: &[(&str, &str)]) -> Self {
            let id = mcode_id('d');
            let identity = sample_identity();
            let root = temp_dir("asb-mcode-store-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let mut env = env_from(&[
                ("HOME", &root_str),
                ("XDG_RUNTIME_DIR", &root_str),
                ("CLAUDE_CONFIG_DIR", &join(&[&root_str, "claude"])),
            ]);
            for (k, v) in extra {
                env.insert((*k).into(), (*v).into());
            }
            let file = mcode_store_file(&mcode_data_dir(&env, &root_str).unwrap());
            let at = 1_000_000.0;
            let time = Rc::new(Cell::new(at + 50_000.0));
            let mut initial = make_record(&id, &root_str, &identity);
            initial.state = AgyState::Working;
            initial.event = Some("PostToolUse".into());
            initial.state_at_ms = at;
            let record = Rc::new(RefCell::new(initial));
            let typed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

            let mut cfg = McodeBindConfig::new(Some(identity.clone()), env, root_str.clone(), Platform::Linux, None);
            cfg.kitty_delivery = false;
            cfg.records_dir = join(&[&root_str, "records"]);
            let time_now = Rc::clone(&time);
            cfg.now = Rc::new(move || time_now.get());
            let rec_read = Rc::clone(&record);
            cfg.read = Rc::new(move || {
                let r = rec_read.borrow().clone();
                Box::pin(async move { Ok(vec![r]) })
            });
            let ticks = identity.agy_start_ticks.clone();
            cfg.start_of = Rc::new(move |_| {
                let t = ticks.clone();
                Box::pin(async move { Some(t) })
            });
            let typed_c = Rc::clone(&typed);
            cfg.console_input = Some(Rc::new(move |_, text| {
                typed_c.borrow_mut().push(text);
                Box::pin(async { Ok(outcome(true, true)) })
            }));
            let binding = McodeBinding::new(cfg).unwrap();
            Self { _root: root, file, at, time, record, typed, binding }
        }

        fn sql(&self, work: impl FnOnce(&Connection)) {
            fs::create_dir_all(dirname(&self.file)).unwrap();
            let db = Connection::open(&self.file).unwrap();
            work(&db);
        }

        fn row(&self, status: &str, updated_at_ms: f64) {
            let id = mcode_id('d');
            self.sql(|db| {
                db.execute(
                    "create table if not exists local_runtime_sessions (session_id text primary key, status text, updated_at_ms integer)",
                    [],
                )
                .unwrap();
                db.execute(
                    "insert or replace into local_runtime_sessions values (?1, ?2, ?3)",
                    rusqlite::params![id, status, updated_at_ms as i64],
                )
                .unwrap();
            });
        }

        async fn status(&self) -> String {
            self.binding.tick().await.unwrap();
            let bridge = self.binding.current(None).unwrap().bridge;
            let saved = runtime_status(&bridge);
            assert_eq!(bridge.host_runtime().await.unwrap().status.as_str(), saved);
            saved
        }
    }

    #[test]
    fn an_mcode_turn_that_ended_only_in_the_store_makes_the_session_idle_until_next_hook() {
        run(async {
            for (state, status) in
                [(AgyState::Working, "aborted"), (AgyState::Question, "aborted"), (AgyState::Working, "error")]
            {
                let f = StoreFixture::new(&[]);
                f.record.borrow_mut().state = state;
                f.row(status, f.at + 1.0);
                assert_eq!(f.status().await, "idle");
                {
                    let mut r = f.record.borrow_mut();
                    r.state = AgyState::Working;
                    r.event = Some("PreInvocation".into());
                    r.state_at_ms = f.at + 2.0;
                }
                assert_eq!(f.status().await, "busy");
                f.binding.close().await.unwrap();
            }
        });
    }

    #[test]
    fn an_mcode_session_stays_busy_without_a_later_ended_row_that_is_one_second_old() {
        run(async {
            let f = StoreFixture::new(&[]);
            assert_eq!(f.status().await, "busy");
            f.sql(|db| {
                db.execute("create table other (id text)", []).unwrap();
            });
            assert_eq!(f.status().await, "busy");
            f.row("started", f.at + 1.0);
            assert_eq!(f.status().await, "busy");
            f.row("aborted", f.at - 1.0);
            assert_eq!(f.status().await, "busy");
            let now = f.time.get();
            f.row("aborted", now - 999.0);
            assert_eq!(f.status().await, "busy");
            f.time.set(now + 1.0);
            assert_eq!(f.status().await, "idle");
            assert!(ended_in_store(&f.file, &f.record.borrow(), f.time.get()));
            f.binding.close().await.unwrap();
        });
    }

    #[test]
    fn a_hook_record_just_after_end_of_mcode_turn_keeps_session_busy_for_one_minute_at_most() {
        run(async {
            let f = StoreFixture::new(&[]);
            f.row("aborted", f.at - 1.0);
            f.time.set(f.time.get() + 9_999.0);
            assert_eq!(f.status().await, "busy");
            f.time.set(f.time.get() + 1.0);
            assert_eq!(f.status().await, "idle");
            f.binding.close().await.unwrap();
        });
    }

    #[test]
    fn a_message_waiting_behind_an_interrupted_mcode_turn_goes_out_after_store_has_its_end() {
        run(async {
            let f = StoreFixture::new(&[]);
            f.row("started", f.at + 1.0);
            f.binding.tick().await.unwrap();
            let bridge = f.binding.current(None).unwrap().bridge;
            // Send a phone-input frame from a relay Phone row to this mcode receiver.
            let sender_dir = temp_dir("asb-mcode-sender-");
            let sender_root = sender_dir.path().to_str().unwrap();
            let sender_sock = join(&[sender_root, "sender.sock"]);
            let sender_inbox = asb_bridge::peer::inbox(sender_root, |_| Ok(()), Some("sender.sock"), None).unwrap();
            let ppid = rustix::process::getppid().map_or(1, |p| p.as_raw_nonzero().get() as u32);
            let sessions_dir = join(&[bridge.config_dir(), "sessions"]);
            fs::create_dir_all(&sessions_dir).unwrap();
            let row_file = join(&[&sessions_dir, &format!("{ppid}.json")]);
            fs::write(
                &row_file,
                json!({
                    "pid": ppid,
                    "name": "Phone",
                    "sessionId": random_uuid(),
                    "entrypoint": "asb-relay",
                    "messagingSocketPath": sender_sock,
                    "cwd": sender_root,
                    "peerProtocol": 1
                })
                .to_string(),
            )
            .unwrap();
            let receiver_peer = asb_bridge::peer::find_peer(bridge.config_dir(), bridge.thread_id()).unwrap();
            let frame = Lossless::from(json!({
                "msgV": 1,
                "type": "phone-input",
                "msg_id": random_uuid(),
                "from": format!("uds:{sender_sock}"),
                "session_id": bridge.thread_id(),
                "text": "hello"
            }));
            assert!(
                asb_bridge::peer::send_frames(
                    bridge.config_dir(),
                    &receiver_peer,
                    &[frame],
                    asb_bridge::peer::SendOptions::default(),
                )
                .await
                .unwrap()
            );
            // Wait for the receiver inbox task to ingest the frame before polling.
            let mut ingested = false;
            for _ in 0..200 {
                if matches!(bridge.status().unwrap().get("unreadCount"), Some(Lossless::Number(n)) if *n >= 1.0) {
                    ingested = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert!(ingested, "phone-input frame was not ingested");
            f.binding.tick().await.unwrap();
            assert!(f.typed.borrow().is_empty());

            f.row("aborted", f.at + 2.0);
            f.binding.tick().await.unwrap();
            assert_eq!(*f.typed.borrow(), vec!["hello"]);

            let _ = fs::remove_file(&row_file);
            sender_inbox.close().await.unwrap();
            f.binding.close().await.unwrap();
        });
    }

    #[test]
    fn the_mcode_bridge_and_its_keeper_read_store_of_selected_data_folder() {
        run(async {
            let folder = temp_dir("asb-mcode-data-");
            let folder_str = folder.path().to_str().unwrap();
            let extra = [("MINIMAX_DATA_DIR", folder_str), ("MAVIS_DATA_DIR", folder_str), ("MINIMAX_PROFILE", "work")];
            assert_eq!(keeper_env(&env_from(&extra), Platform::Linux), env_from(&extra));
            let f = StoreFixture::new(&extra);
            f.row("aborted", f.at + 1.0);
            assert!(Path::new(&mcode_store_file(folder_str)).exists());
            assert_eq!(f.status().await, "idle");
            f.binding.close().await.unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn resumed_mcode_session_accepts_non_utf8_cwd_via_lossy_readlink() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        use std::process::{Command, Stdio};

        run(async {
            let root = temp_dir("asb-mcode-nonutf8-");
            let root_str = root.path().to_str().unwrap();
            let bad_dir = root.path().join(OsStr::from_bytes(b"dir-\xff-mcode"));
            fs::create_dir(&bad_dir).unwrap();

            let mut child = Command::new("sleep")
                .arg("10")
                .current_dir(&bad_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            let ticks = asb_core::agy::screen::session_start(pid, Platform::CURRENT).unwrap();

            let session_id = mcode_id('e');
            let config = join(&[root_str, "claude"]);
            let env = env_from(&[
                ("HOME", root_str),
                ("XDG_RUNTIME_DIR", root_str),
                ("CLAUDE_CONFIG_DIR", &config),
                ("ASB_MCODE_SESSION", &session_id),
            ]);
            let identity = KeeperIdentity {
                agy_pid: pid,
                agy_start_ticks: ticks,
                kitty_pid: None,
                kitty_window_id: None,
                kitty_listen_on: None,
            };
            let mut cfg = McodeBindConfig::new(Some(identity), env, root_str.into(), Platform::Linux, None);
            cfg.kitty_delivery = false;
            cfg.read = Rc::new(|| Box::pin(async { Ok(Vec::new()) }));
            let binding = McodeBinding::new(cfg).unwrap();
            let tick_res = binding.tick().await;
            let peer_rows = asb_bridge::peer::peers(&config).unwrap_or_default();
            let close_res = binding.close().await;
            let _ = child.kill();
            let _ = child.wait();

            assert!(tick_res.unwrap());
            close_res.unwrap();
            let bridge_id = mcode_bridge_id(&session_id);
            let peer = peer_rows.into_iter().find(|p| p.session_id == bridge_id).expect("receiver should bind");
            assert!(
                peer.cwd.to_string_lossy().contains("dir-\u{FFFD}-mcode"),
                "expected lossy U+FFFD cwd, got {:?}",
                peer.cwd.to_string_lossy()
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn r1_mcode_server_does_not_wait_for_slow_list_sessions_at_end() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::{Duration, Instant};
        use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
        use tokio::net::TcpListener;
        use tokio::sync::Notify;

        run(async {
            let root = temp_dir("asb-mcode-r1-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let run_dir = join(&[&root_str, "run"]);
            let asb_run = join(&[&run_dir, "asb"]);
            fs::create_dir_all(&asb_run).unwrap();
            fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&asb_run, fs::Permissions::from_mode(0o700)).unwrap();

            let hit = Rc::new(Notify::new());
            let hit_s = Rc::clone(&hit);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let engine_task = tokio::task::spawn_local(async move {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    hit_s.notify_one();
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 12\r\n\r\n{\"peers\":[]}")
                        .await;
                }
            });

            let svc_path = join(&[&asb_run, "service.json"]);
            let svc_body =
                json!({ "schema": 1, "pid": std::process::id(), "port": port, "sourceToken": "a".repeat(64) });
            fs::write(&svc_path, svc_body.to_string()).unwrap();
            fs::set_permissions(&svc_path, fs::Permissions::from_mode(0o600)).unwrap();

            let id = mcode_id('f');
            let identity = sample_identity();
            let env = env_from(&[
                ("HOME", &root_str),
                ("XDG_RUNTIME_DIR", &run_dir),
                ("CLAUDE_CONFIG_DIR", &join(&[&root_str, "claude"])),
            ]);
            let mut rec = make_record(&id, &root_str, &identity);
            rec.state = AgyState::Idle;
            let mut cfg =
                McodeBindConfig::new(Some(identity.clone()), env.clone(), root_str.clone(), Platform::Linux, None);
            cfg.kitty_delivery = false;
            cfg.read = Rc::new(move || {
                let r = rec.clone();
                Box::pin(async move { Ok(vec![r]) })
            });
            let ticks = identity.agy_start_ticks.clone();
            cfg.start_of = Rc::new(move |_| {
                let t = ticks.clone();
                Box::pin(async move { Some(t) })
            });
            let binding = McodeBinding::new(cfg).unwrap();
            let (mut in_w, in_r) = tokio::io::duplex(4096);
            let (out_w, out_r) = tokio::io::duplex(4096);
            let server_task = tokio::task::spawn_local(async move {
                run_mcode_server_io(
                    binding,
                    None,
                    join(&[&root_str, "mcode.js"]),
                    env,
                    Rc::new(|| false),
                    in_r,
                    out_w,
                    Duration::from_millis(50),
                    false,
                )
                .await
            });

            let mut lines = BufReader::new(out_r).lines();
            let init = json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }
            });
            in_w.write_all(format!("{init}\n").as_bytes()).await.unwrap();
            let _ = lines.next_line().await.unwrap();
            // Let the first poll bind the session before calling list_sessions.
            tokio::time::sleep(Duration::from_millis(120)).await;
            let list_req = json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "list_sessions", "arguments": {} }
            });
            in_w.write_all(format!("{list_req}\n").as_bytes()).await.unwrap();
            hit.notified().await;

            let t0 = Instant::now();
            drop(in_w);
            server_task.await.unwrap().unwrap();
            let elapsed = t0.elapsed();
            engine_task.abort();
            assert!(
                elapsed < Duration::from_secs(1),
                "mcode server waited for slow list_sessions after EOF: {elapsed:?}"
            );
        });
    }

    #[test]
    fn r2_mcode_server_ends_immediately_when_stdin_closes_during_keeper_wait() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::{Duration, Instant};

        run(async {
            let root = temp_dir("asb-mcode-r2-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let env = env_from(&[
                ("HOME", &root_str),
                ("XDG_RUNTIME_DIR", &root_str),
                ("CLAUDE_CONFIG_DIR", &join(&[&root_str, "claude"])),
            ]);
            let identity = sample_identity();
            let state = mcode_state(&env, &root_str, Platform::Linux);
            let file = KeeperFile::new(&state, identity.clone(), Platform::Linux, None).unwrap();
            // Fresh empty claim file causes handover() to wait up to 5 s.
            fs::write(file.path(), "").unwrap();
            fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600)).unwrap();

            let mut cfg =
                McodeBindConfig::new(Some(identity.clone()), env.clone(), root_str.clone(), Platform::Linux, None);
            cfg.kitty_delivery = false;
            cfg.read = Rc::new(|| Box::pin(async { Ok(Vec::new()) }));
            let binding = McodeBinding::new(cfg).unwrap();
            let (in_w, in_r) = tokio::io::duplex(4096);
            let (out_w, _out_r) = tokio::io::duplex(4096);
            let server_task = tokio::task::spawn_local(async move {
                run_mcode_server_io(
                    binding,
                    Some(file),
                    join(&[&root_str, "mcode.js"]),
                    env,
                    Rc::new(|| false),
                    in_r,
                    out_w,
                    Duration::from_secs(60),
                    false,
                )
                .await
            });
            tokio::time::sleep(Duration::from_millis(150)).await;
            let t0 = Instant::now();
            drop(in_w);
            server_task.await.unwrap().unwrap();
            let elapsed = t0.elapsed();
            assert!(elapsed < Duration::from_secs(1), "mcode server waited for keeper handover after EOF: {elapsed:?}");
        });
    }
}

#[test]
fn r3_screen_dialog_patterns_ignore_only_ascii_case_not_long_s() {
    let border = "─".repeat(20);
    let make = |above: &str, below: &str| format!("{above}\n{border}\n│ prompt\n{border}\n{below}");
    // Long s (U+017F) must NOT trigger ASCII-only dialog regexes.
    assert!(prompt_zone(&make("Allow calling thi\u{017f} tool?", ""), Provider::Agy).is_some());
    assert!(prompt_zone(&make("", "  permi\u{017f}\u{017f}ion required"), Provider::Mcode).is_some());
    assert!(prompt_zone(&make("", "  \u{017f}elect an option"), Provider::Mcode).is_some());
    // ASCII case-insensitive dialogs still block typing.
    assert!(prompt_zone(&make("ALLOW Calling This Tool?", ""), Provider::Agy).is_none());
    assert!(prompt_zone(&make("", "  SELECT an Option"), Provider::Mcode).is_none());
}
