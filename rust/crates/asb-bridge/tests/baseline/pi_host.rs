//! Ported tests from `bridge/test/pi.test.ts` (protocol and host halves) plus BRH-311..BRH-330 and BRH-353 coverage.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use asb_bridge::host::{Delivery, DeliveryError, Host as _, Input, LatestInput, Runtime};
use asb_bridge::pi_host::protocol::{
    LineReader, PiKind, PiState, ToExtension, ToHost, encode_to_extension, parse_protocol_object, parse_to_host,
    unavailable,
};
use asb_bridge::pi_host::{PI_ANSWER_TIMEOUT, PI_RECEIVER_ERROR, create_pi_host, pi_kind};
use asb_core::js::{Lossless, Units, now_ms};

use crate::support::run;

const ID: &str = "019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5d";
const CONNECTOR: &str =
    "[Sent from the connector account Duet 2 (Claude Duet) through ASB. It is an AI account, not the owner.]";
const CONNECTOR_SUFFIX: &str = "[Sent from the connector account Duet 2 (Claude Duet) through ASB. It is an AI account, not the owner. When you reply, also leave a response for this account in its ASB inbox.]";

#[test]
fn the_protocol_one_json_object_per_line_other_lines_skipped_the_unavailable_text() {
    let mut reader = LineReader::new();
    let stream = format!(
        "{}not json\n[1]\n{{\"x\":1}}\n{}",
        encode_to_extension(&ToExtension::Ready),
        encode_to_extension(&ToExtension::Deliver {
            id: Units::from("a"),
            kind: PiKind::Phone,
            text: Units::from("two\nlines"),
        })
    );
    let mut got: Vec<Lossless> = reader
        .push(stream.as_bytes())
        .into_iter()
        .chain(reader.finish())
        .filter_map(|line| parse_protocol_object(&line))
        .collect();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].get("t"), Some(&Units::from("ready").into()));
    assert_eq!(got[1].get("t"), Some(&Units::from("deliver").into()));
    assert_eq!(got[1].get("id"), Some(&Units::from("a").into()));
    assert_eq!(got[1].get("kind"), Some(&Units::from("phone").into()));
    assert_eq!(got[1].get("text"), Some(&Units::from("two\nlines").into()));

    // Line ends: \r\n (including split across chunks), bare \r, trailing line without newline, and U+2028/U+2029 (BRH-353).
    let mut r2 = LineReader::new();
    let mut lines = r2.push(b"{\"t\":\"shutdown\"}\r");
    lines.extend(r2.push(b"\n{\"t\":\"state\",\"state\":\"working\"}\r{\"t\":\"state\",\"state\":\"idle\"}"));
    if let Some(last) = r2.finish() {
        lines.push(last);
    }
    let parsed: Vec<ToHost> = lines.iter().filter_map(|l| parse_to_host(l)).collect();
    assert_eq!(parsed, vec![ToHost::Shutdown, ToHost::State(PiState::Working), ToHost::State(PiState::Idle)]);

    // BRH-353: readline splits on U+2028 and U+2029, breaking a line that embeds them.
    let mut r3 = LineReader::new();
    let bad = encode_to_extension(&ToExtension::Deliver {
        id: Units::from("u"),
        kind: PiKind::Phone,
        text: Units::from("a\u{2028}b"),
    });
    got = r3.push(bad.as_bytes()).into_iter().chain(r3.finish()).filter_map(|l| parse_protocol_object(&l)).collect();
    assert!(got.is_empty(), "U+2028 must split the line as node:readline does: {got:?}");

    // Lone surrogates stay lossless in parse.
    let half = Units::from(vec![b'a' as u16, 0xD800, b'b' as u16]);
    let enc = "{\"t\":\"call\",\"id\":\"a\\ud800b\",\"tool\":\"status\"}\n";
    let mut r4 = LineReader::new();
    let back = r4.push(enc.as_bytes()).into_iter().filter_map(|l| parse_to_host(&l)).next().unwrap();
    assert_eq!(back, ToHost::Call { id: half, tool: Units::from("status"), args: None });

    assert_eq!(unavailable("Bun was not found"), "ASB Bridge is not available: Bun was not found.");
    assert_eq!(unavailable("The sidecar stopped."), "ASB Bridge is not available: The sidecar stopped.");
    assert_eq!(unavailable("Two dots.."), "ASB Bridge is not available: Two dots..");
}

#[test]
fn host_delivery_kinds_phone_text_is_plain_peer_keeps_frame_connector_keeps_attribution() {
    run(async {
        assert_eq!(
            [
                pi_kind(&Units::from("hi"), true),
                pi_kind(&Units::from(format!("{CONNECTOR}\nhi").as_str()), true),
                pi_kind(&Units::from(format!("hi\n{CONNECTOR_SUFFIX}").as_str()), true),
                pi_kind(&Units::from(format!("{CONNECTOR}\nhi").as_str()), false),
                pi_kind(&Units::from("hi"), false),
            ],
            [PiKind::Phone, PiKind::Connector, PiKind::Connector, PiKind::Peer, PiKind::Peer]
        );

        let sent: Rc<RefCell<Vec<ToExtension>>> = Rc::new(RefCell::new(Vec::new()));
        let handle_slot: Rc<RefCell<Option<asb_bridge::pi_host::PiHostHandle>>> = Rc::new(RefCell::new(None));
        let sent_c = Rc::clone(&sent);
        let slot_c = Rc::clone(&handle_slot);
        let (host, handle) = create_pi_host(
            ID.into(),
            None,
            std::process::id(),
            Rc::new(move |msg: ToExtension| {
                sent_c.borrow_mut().push(msg.clone());
                if let ToExtension::Deliver { id, .. } = msg {
                    let slot = Rc::clone(&slot_c);
                    tokio::task::spawn_local(async move {
                        if let Some(h) = slot.borrow().as_ref() {
                            h.answer_delivered(Some(&id.to_string_lossy()));
                        }
                    });
                }
            }),
            Some(Duration::from_millis(200)),
        );
        handle_slot.replace(Some(handle.clone()));

        let mk = |id: &str, text: &str, phone: bool| Delivery {
            input_id: id.into(),
            text: Units::from(text),
            named_message: true,
            agy_queue: None,
            phone,
        };

        assert_eq!(host.receiver_error(), PI_RECEIVER_ERROR);
        assert_eq!(host.deliver(mk("i1", "Hello from the phone.", true)).await.unwrap().status, "started");
        assert_eq!(
            host.deliver(mk("i2", "Peer message from codex-peer\nhello", false)).await.unwrap().status,
            "started"
        );
        handle.set_state(PiState::Working);
        assert_eq!(
            host.deliver(mk("i3", &format!("Run the tests.\n{CONNECTOR_SUFFIX}"), true)).await.unwrap().status,
            "steered"
        );
        assert_eq!(
            &sent.borrow()[..3],
            &[
                ToExtension::Deliver {
                    id: Units::from("i1"),
                    kind: PiKind::Phone,
                    text: Units::from("Hello from the phone."),
                },
                ToExtension::Deliver {
                    id: Units::from("i2"),
                    kind: PiKind::Peer,
                    text: Units::from("Peer message from codex-peer\nhello"),
                },
                ToExtension::Deliver {
                    id: Units::from("i3"),
                    kind: PiKind::Connector,
                    text: Units::from(format!("Run the tests.\n{CONNECTOR_SUFFIX}").as_str()),
                },
            ]
        );
        // The follow-up started the run: it is the run's origin.
        assert_eq!(
            host.inputs(Vec::new()).await.unwrap().latest,
            LatestInput::Input(Input { id: "i2".into(), client_id: Some("i2".into()) })
        );
        // A phone steer joins the current run; the queued connector message is the origin of the next run.
        host.deliver(mk("i4", "Steer.", true)).await.unwrap();
        assert_eq!(
            host.inputs(Vec::new()).await.unwrap().latest,
            LatestInput::Input(Input { id: "i4".into(), client_id: Some("i4".into()) })
        );
        handle.set_state(PiState::Idle);
        handle.set_state(PiState::Working);
        assert_eq!(
            host.inputs(Vec::new()).await.unwrap().latest,
            LatestInput::Input(Input { id: "i3".into(), client_id: Some("i3".into()) })
        );
        assert_eq!(host.runtime().await.unwrap(), Runtime::new("busy", "unknown"));
        // A working turn with no queued delivery has null (owner) as origin.
        handle.set_state(PiState::Idle);
        handle.set_state(PiState::Working);
        assert_eq!(host.inputs(Vec::new()).await.unwrap().latest, LatestInput::None);

        // Refusal, empty refusal default, timeout (unknown, not DeliveryRefused), late delivered, and close.
        let ref_slot: Rc<RefCell<Option<asb_bridge::pi_host::PiHostHandle>>> = Rc::new(RefCell::new(None));
        let ref_c = Rc::clone(&ref_slot);
        let (refusing, ref_handle) = create_pi_host(
            ID.into(),
            None,
            std::process::id(),
            Rc::new(move |msg: ToExtension| {
                if let ToExtension::Deliver { id, .. } = msg {
                    let id_s = id.to_string_lossy();
                    let slot = Rc::clone(&ref_c);
                    if id_s == "r1" || id_s == "r1-empty" {
                        let reason = if id_s == "r1" { Some("Pi is not ready".into()) } else { None };
                        tokio::task::spawn_local(async move {
                            if let Some(h) = slot.borrow().as_ref() {
                                h.answer_refused(Some(&id_s), reason);
                            }
                        });
                    }
                }
            }),
            Some(Duration::from_millis(40)),
        );
        ref_slot.replace(Some(ref_handle.clone()));

        let err1 = refusing.deliver(mk("r1", "x", true)).await.unwrap_err();
        assert!(matches!(err1, DeliveryError::Refused(ref r) if r.0 == "Pi is not ready"));
        let err_empty = refusing.deliver(mk("r1-empty", "x", true)).await.unwrap_err();
        assert!(matches!(err_empty, DeliveryError::Refused(ref r) if r.0 == "Pi refused the message."));

        // Timeout yields DeliveryError::Failed (unknown) and late delivered still marks consumed.
        let err2 = refusing.deliver(mk("r2", "x", true)).await.unwrap_err();
        assert!(matches!(err2, DeliveryError::Failed(ref e) if e.to_string() == PI_ANSWER_TIMEOUT));
        ref_handle.answer_delivered(Some("r2"));
        assert_eq!(
            refusing.inputs(Vec::new()).await.unwrap().consumed,
            vec![Input { id: "r2".into(), client_id: Some("r2".into()) }]
        );

        // Open delivery when close() runs ends as Failed("The Pi session ended."); after close, new ones are Refused.
        let (closing_host, closing_handle) =
            create_pi_host(ID.into(), None, std::process::id(), Rc::new(|_| {}), Some(Duration::from_secs(5)));
        let ch = closing_handle.clone();
        let open = tokio::task::spawn_local(async move { closing_host.deliver(mk("open1", "x", true)).await });
        tokio::task::yield_now().await;
        ch.close();
        let open_err = open.await.unwrap().unwrap_err();
        assert!(matches!(open_err, DeliveryError::Failed(ref e) if e.to_string() == "The Pi session ended."));

        ref_handle.close();
        let err3 = refusing.deliver(mk("r3", "x", true)).await.unwrap_err();
        assert!(matches!(err3, DeliveryError::Refused(ref r) if r.0 == "The Pi session ended."));
    });
}

#[cfg(unix)]
mod unix_pi {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;
    use std::time::Instant;

    use asb_bridge::bridge::Bridge;
    use asb_bridge::peer::{SendOptions, inbox, peers, phone_input_frame, send_frames};
    use asb_bridge::pi_host::{PiRunConfig, run_pi_host_io};
    use asb_core::path::join;
    use asb_core::platform::{Env, Platform};
    use asb_core::process::random_uuid;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::sync::{Notify, mpsc};

    fn temp_dir(prefix: &str) -> TempDir {
        let dir = tempfile::Builder::new().prefix(prefix).tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn env_from(pairs: &[(&str, &str)]) -> Env {
        let mut e = Env::new();
        for (k, v) in pairs {
            e.insert((*k).into(), (*v).into());
        }
        e
    }

    type OutputWrite = Rc<dyn Fn(&str)>;

    fn output_sink() -> (OutputWrite, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let write: OutputWrite = Rc::new(move |text| {
            let _ = tx.send(text.to_owned());
        });
        (write, rx)
    }

    async fn read_json_line(rx: &mut mpsc::UnboundedReceiver<String>) -> Value {
        let line = rx.recv().await.expect("unexpected EOF on sidecar stdout");
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn the_sidecar_registers_a_pi_asb_bridge_receiver_peer_message_reaches_it_framed_and_shutdown_unregisters() {
        run(async {
            let root = temp_dir("asb-pi-host-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let config_dir = join(&[&root_str, "claude"]);
            fs::create_dir_all(join(&[&config_dir, "sessions"])).unwrap();
            fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(join(&[&config_dir, "sessions"]), fs::Permissions::from_mode(0o700)).unwrap();
            let env =
                env_from(&[("HOME", &root_str), ("XDG_RUNTIME_DIR", &root_str), ("CLAUDE_CONFIG_DIR", &config_dir)]);
            let ext_dir = join(&[&root_str, "ext"]);
            fs::create_dir_all(&ext_dir).unwrap();
            let cfg = PiRunConfig {
                folder: ext_dir,
                env: env.clone(),
                home: root_str.clone(),
                platform: Platform::Linux,
                pid: std::process::id(),
                answer_wait: None,
                handle_signals: false,
            };
            let (mut in_w, in_r) = tokio::io::duplex(8192);
            let (out_w, mut out) = output_sink();
            let sidecar = tokio::task::spawn_local(async move { run_pi_host_io(cfg, in_r, out_w, None).await });

            let hello = json!({ "t": "hello", "sessionId": ID, "cwd": root_str, "title": "Demo", "pid": 1 });
            in_w.write_all(format!("{hello}\n").as_bytes()).await.unwrap();
            assert_eq!(read_json_line(&mut out).await, json!({ "t": "ready" }));
            assert_eq!(read_json_line(&mut out).await, json!({ "t": "status", "receiver": true, "reason": "" }));

            let rows = peers(&config_dir).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].entrypoint.as_deref(), Some("pi-asb-bridge"));
            assert_eq!(rows[0].session_id, ID);
            assert!(rows[0].name.to_string_lossy().starts_with("pi-demo"));
            let raw_row: Value = serde_json::from_str(
                &fs::read_to_string(join(&[&config_dir, "sessions", &format!("{}.json", std::process::id())])).unwrap(),
            )
            .unwrap();
            assert_eq!(raw_row["piSessionId"], ID);

            // status call adds piSessionId and registered.
            in_w.write_all(b"{\"t\":\"call\",\"id\":\"c1\",\"tool\":\"status\",\"args\":{}}\n").await.unwrap();
            let res = read_json_line(&mut out).await;
            assert_eq!(res["t"], "result");
            assert_eq!(res["id"], "c1");
            assert_eq!(res["ok"], true);
            let status_body: Value = serde_json::from_str(res["text"].as_str().unwrap()).unwrap();
            assert_eq!(status_body["piSessionId"], ID);
            assert_eq!(status_body["registered"], true);

            // Peer sends a message from a second Bridge with a distinct live child PID.
            let mut sleeper = std::process::Command::new("sleep")
                .arg("30")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let sender_id = random_uuid();
            let (sender_host, _) =
                create_pi_host(sender_id.clone(), Some("Sender".into()), sleeper.id(), Rc::new(|_| {}), None);
            let sender = Bridge::with_env(
                &sender_id,
                &config_dir,
                &join(&[&root_str, "sender-state"]),
                "",
                Rc::new(sender_host),
                env.clone(),
            )
            .unwrap();
            let socks = join(&[&root_str, "socks"]);
            fs::create_dir_all(&socks).unwrap();
            fs::set_permissions(&socks, fs::Permissions::from_mode(0o700)).unwrap();
            sender.start(&socks, &root_str, None).await.unwrap();

            let msg = Units::from("hello pi");
            let send_fut = sender.send_message(ID, Some(&msg), false);
            let (send_res, deliver_msg) = tokio::join!(send_fut, async {
                let d = read_json_line(&mut out).await;
                assert_eq!(d["t"], "deliver");
                assert_eq!(d["kind"], "peer");
                let text = d["text"].as_str().unwrap();
                assert!(text.contains("Peer message from") && text.ends_with("\nhello pi"), "{text}");
                let ack = json!({ "t": "delivered", "id": d["id"] });
                in_w.write_all(format!("{ack}\n").as_bytes()).await.unwrap();
                d
            });
            let _ = deliver_msg;
            send_res.unwrap();

            in_w.write_all(b"{\"t\":\"shutdown\"}\n").await.unwrap();
            assert_eq!(sidecar.await.unwrap().unwrap(), 0);
            sender.close().await.unwrap();
            let _ = sleeper.kill();
            let _ = sleeper.wait();
            assert!(!Path::new(&join(&[&config_dir, "sessions", &format!("{}.json", std::process::id())])).exists());
        });
    }

    #[test]
    fn a_late_answer_records_unknown_marks_consumed_and_sender_gets_no_drop_receipt() {
        run(async {
            let root = temp_dir("asb-pi-late-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let config_dir = join(&[&root_str, "claude"]);
            fs::create_dir_all(join(&[&config_dir, "sessions"])).unwrap();
            fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(join(&[&config_dir, "sessions"]), fs::Permissions::from_mode(0o700)).unwrap();
            let env =
                env_from(&[("HOME", &root_str), ("XDG_RUNTIME_DIR", &root_str), ("CLAUDE_CONFIG_DIR", &config_dir)]);
            let socks = join(&[&root_str, "socks"]);
            fs::create_dir_all(&socks).unwrap();
            fs::set_permissions(&socks, fs::Permissions::from_mode(0o700)).unwrap();

            let held: Rc<RefCell<Vec<ToExtension>>> = Rc::new(RefCell::new(Vec::new()));
            let held_c = Rc::clone(&held);
            let (pi_host, handle) = create_pi_host(
                ID.into(),
                Some("Demo".into()),
                std::process::id(),
                Rc::new(move |m| held_c.borrow_mut().push(m)),
                Some(Duration::from_millis(80)),
            );
            let receiver = Bridge::with_env(
                ID,
                &config_dir,
                &join(&[&root_str, "pi-state"]),
                "",
                Rc::new(pi_host.clone()),
                env.clone(),
            )
            .unwrap();
            receiver.start(&socks, &root_str, None).await.unwrap();

            let mut sleeper = std::process::Command::new("sleep")
                .arg("30")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let sender_id = random_uuid();
            let (sender_host, _) =
                create_pi_host(sender_id.clone(), Some("Sender".into()), sleeper.id(), Rc::new(|_| {}), None);
            let sender = Bridge::with_env(
                &sender_id,
                &config_dir,
                &join(&[&root_str, "sender-state"]),
                "",
                Rc::new(sender_host),
                env,
            )
            .unwrap();
            sender.start(&socks, &root_str, None).await.unwrap();

            let _ = sender.send_message(ID, Some(&Units::from("hello pi")), false).await;
            let deadline = Instant::now() + Duration::from_secs(3);
            let inbound_status = loop {
                let st = receiver.status().unwrap();
                let found = st.get("messages").and_then(|m| match m {
                    Lossless::Array(items) => items.iter().find_map(|item| {
                        (item.get("direction") == Some(&Units::from("in").into()))
                            .then(|| item.get("status").cloned())
                            .flatten()
                    }),
                    _ => None,
                });
                if found == Some(Units::from("unknown").into()) || Instant::now() >= deadline {
                    break found;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            assert_eq!(inbound_status, Some(Units::from("unknown").into()));
            assert_eq!(held.borrow().len(), 1);
            let delivered_id = match held.borrow().first() {
                Some(ToExtension::Deliver { id, .. }) => id.to_string_lossy(),
                other => panic!("expected deliver, got {other:?}"),
            };
            handle.answer_delivered(Some(&delivered_id));
            assert_eq!(pi_host.inputs(Vec::new()).await.unwrap().consumed.len(), 1);
            let sender_out_dropped = sender.status().unwrap().get("messages").is_some_and(|m| match m {
                Lossless::Array(items) => items.iter().any(|item| {
                    item.get("direction") == Some(&Units::from("out").into())
                        && item.get("status") == Some(&Units::from("dropped").into())
                }),
                _ => false,
            });
            assert!(!sender_out_dropped);

            sender.close().await.unwrap();
            receiver.close().await.unwrap();
            let _ = sleeper.kill();
            let _ = sleeper.wait();
        });
    }

    #[test]
    fn bad_uuid_ignores_second_hello_and_calls_return_unavailable() {
        run(async {
            let root = temp_dir("asb-pi-bad-uuid-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let env = env_from(&[("HOME", &root_str), ("XDG_RUNTIME_DIR", &root_str)]);
            let cfg = PiRunConfig {
                folder: root_str.clone(),
                env,
                home: root_str.clone(),
                platform: Platform::Linux,
                pid: std::process::id(),
                answer_wait: None,
                handle_signals: false,
            };
            let (mut in_w, in_r) = tokio::io::duplex(4096);
            let (out_w, mut out) = output_sink();
            let task = tokio::task::spawn_local(async move { run_pi_host_io(cfg, in_r, out_w, None).await });
            // Second hello is ignored; call waits for start.
            in_w.write_all(
                format!(
                    "{{\"t\":\"hello\",\"sessionId\":\"not-a-uuid\",\"cwd\":\"{root_str}\"}}\n\
                     {{\"t\":\"hello\",\"sessionId\":\"{ID}\",\"cwd\":\"{root_str}\"}}\n\
                     {{\"t\":\"call\",\"id\":\"c1\",\"tool\":\"status\",\"args\":{{}}}}\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            assert_eq!(read_json_line(&mut out).await, json!({ "t": "ready" }));
            assert_eq!(
                read_json_line(&mut out).await,
                json!({ "t": "status", "receiver": false, "reason": "This Pi session ID is not a UUID" })
            );
            assert_eq!(
                read_json_line(&mut out).await,
                json!({ "t": "result", "id": "c1", "ok": false, "text": "ASB Bridge is not available: This Pi session ID is not a UUID." })
            );
            // A call in the lines after the shutdown gets its answer.
            in_w.write_all(b"{\"t\":\"shutdown\"}\n{\"t\":\"call\",\"id\":\"c2\",\"tool\":\"status\"}\n")
                .await
                .unwrap();
            assert_eq!(read_json_line(&mut out).await["id"], "c2");
            assert_eq!(task.await.unwrap().unwrap(), 0);
        });
    }

    #[test]
    fn a_shutdown_right_after_hello_drops_a_message_that_waits_in_the_state_file() {
        run(async {
            let root = temp_dir("asb-pi-at-once-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let (config_dir, state_dir) = (join(&[&root_str, "claude"]), join(&[&root_str, "state"]));
            for folder in [&config_dir, &join(&[&config_dir, "sessions"]), &state_dir] {
                fs::create_dir(folder).unwrap();
                fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let config = json!({ "claudeConfigDir": config_dir, "stateDir": state_dir });
            fs::write(join(&[&root_str, "asb-bridge.json"]), config.to_string()).unwrap();
            let database = join(&[&state_dir, &format!("{ID}.sqlite")]);
            // The first run makes the tables. The end comes in the same write as the hello, or some moments later.
            for (id, is_later) in [("", false), ("one", false), ("two", true)] {
                if !id.is_empty() {
                    let row = "INSERT INTO messages(id,peer_id,direction,kind,text,status,created_at) \
                         VALUES(?,'55555555-5555-4555-8555-555555555555','in','message','one','pending',?)";
                    rusqlite::Connection::open(&database)
                        .unwrap()
                        .execute(row, rusqlite::params![id, now_ms()])
                        .unwrap();
                }
                let cfg = PiRunConfig {
                    folder: root_str.clone(),
                    env: env_from(&[("HOME", &root_str), ("XDG_RUNTIME_DIR", &root_str)]),
                    home: root_str.clone(),
                    platform: Platform::Linux,
                    pid: std::process::id(),
                    answer_wait: Some(Duration::from_millis(200)),
                    handle_signals: false,
                };
                let (mut in_w, in_r) = tokio::io::duplex(4096);
                let (out_w, mut out) = output_sink();
                let hello = json!({ "t": "hello", "sessionId": ID, "cwd": root_str });
                in_w.write_all(format!("{hello}\n").as_bytes()).await.unwrap();
                let end = async {
                    if is_later {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    in_w.write_all(b"{\"t\":\"shutdown\"}\n").await.unwrap();
                };
                let ((), code) = tokio::join!(biased; end, run_pi_host_io(cfg, in_r, out_w, None));
                assert_eq!(code.unwrap(), 0);
                let mut kinds = Vec::new();
                while let Ok(line) = out.try_recv() {
                    kinds.push(serde_json::from_str::<Value>(&line).unwrap()["t"].as_str().unwrap().to_owned());
                }
                assert_eq!(kinds, ["ready", "status"]);
            }
            let database = rusqlite::Connection::open(&database).unwrap();
            let query = "SELECT count(*) FROM messages WHERE status='dropped'";
            assert_eq!(database.query_row(query, [], |row| row.get::<_, i64>(0)).unwrap(), 2);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn asb_bridge_json_state_after_start_unknown_tool_zod_error_and_fast_eof_on_slow_call() {
        run(async {
            let root2 = temp_dir("asb-pi-order-");
            let r2 = root2.path().to_str().unwrap().to_owned();
            let run_dir = join(&[&r2, "run"]);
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
                    let mut b = [0u8; 1024];
                    let _ = sock.read(&mut b).await;
                    hit_s.notify_one();
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            });
            let svc = join(&[&asb_run, "service.json"]);
            fs::write(
                &svc,
                json!({ "schema": 1, "pid": std::process::id(), "port": port, "sourceToken": "a".repeat(64) })
                    .to_string(),
            )
            .unwrap();
            fs::set_permissions(&svc, fs::Permissions::from_mode(0o600)).unwrap();

            let claude2 = join(&[&r2, "claude"]);
            let state2 = join(&[&r2, "state"]);
            fs::create_dir_all(join(&[&claude2, "sessions"])).unwrap();
            fs::set_permissions(&claude2, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(join(&[&claude2, "sessions"]), fs::Permissions::from_mode(0o700)).unwrap();
            // Custom folder via asb-bridge.json (BRH-319).
            let ext2 = join(&[&r2, "ext"]);
            fs::create_dir_all(&ext2).unwrap();
            fs::write(
                join(&[&ext2, "asb-bridge.json"]),
                json!({ "claudeConfigDir": claude2, "stateDir": state2 }).to_string(),
            )
            .unwrap();

            let env2 = env_from(&[("HOME", &r2), ("XDG_RUNTIME_DIR", &run_dir)]);
            let cfg2 = PiRunConfig {
                folder: ext2,
                env: env2,
                home: r2.clone(),
                platform: Platform::Linux,
                pid: std::process::id(),
                answer_wait: None,
                handle_signals: false,
            };
            let (mut in_w2, in_r2) = tokio::io::duplex(8192);
            let (out_w2, mut out2) = output_sink();
            let task2 = tokio::task::spawn_local(async move { run_pi_host_io(cfg2, in_r2, out_w2, None).await });

            // Send hello + state(working) + unknown tool + bad send_message in one write.
            in_w2
                .write_all(
                    format!(
                        "{{\"t\":\"hello\",\"sessionId\":\"{ID}\",\"cwd\":\"{r2}\"}}\n\
                         {{\"t\":\"state\",\"state\":\"working\"}}\n\
                         {{\"t\":\"call\",\"id\":\"u1\",\"tool\":\"nope\",\"args\":{{}}}}\n\
                         {{\"t\":\"call\",\"id\":\"z1\",\"tool\":\"send_message\",\"args\":{{\"text\":123}}}}\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            assert_eq!(read_json_line(&mut out2).await, json!({ "t": "ready" }));
            assert_eq!(read_json_line(&mut out2).await, json!({ "t": "status", "receiver": true, "reason": "" }));
            let mut results = Vec::new();
            results.push(read_json_line(&mut out2).await);
            results.push(read_json_line(&mut out2).await);
            let by_id = |id: &str| results.iter().find(|v| v["id"] == id).unwrap().clone();
            assert_eq!(by_id("u1"), json!({ "t": "result", "id": "u1", "ok": false, "text": "Unknown tool: nope." }));
            assert_eq!(by_id("z1")["ok"], false);
            assert!(by_id("z1")["text"].as_str().unwrap().contains("expected string"));

            // State applied after start: verify status shows busy.
            tokio::time::sleep(Duration::from_millis(50)).await;
            in_w2.write_all(b"{\"t\":\"call\",\"id\":\"s1\",\"tool\":\"status\",\"args\":{}}\n").await.unwrap();
            let s1 = read_json_line(&mut out2).await;
            let body: Value = serde_json::from_str(s1["text"].as_str().unwrap()).unwrap();
            assert_eq!(body["runtime"]["status"], "busy");

            // Slow list_sessions must not hold EOF shutdown.
            in_w2.write_all(b"{\"t\":\"call\",\"id\":\"l1\",\"tool\":\"list_sessions\",\"args\":{}}\n").await.unwrap();
            hit.notified().await;
            let t0 = Instant::now();
            drop(in_w2);
            assert_eq!(task2.await.unwrap().unwrap(), 0);
            let elapsed = t0.elapsed();
            engine_task.abort();
            assert!(elapsed < Duration::from_secs(1), "EOF waited on slow list_sessions: {elapsed:?}");
            assert!(Path::new(&join(&[&state2, &format!("{ID}.sqlite")])).exists());
        });
    }

    #[test]
    fn state_messages_during_open_delivery_do_not_wait_for_previous_update() {
        run(async {
            let root = temp_dir("asb-pi-state-open-");
            let r = root.path().to_str().unwrap().to_owned();
            let claude = join(&[&r, "claude"]);
            fs::create_dir_all(join(&[&claude, "sessions"])).unwrap();
            fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(join(&[&claude, "sessions"]), fs::Permissions::from_mode(0o700)).unwrap();
            let env = env_from(&[("HOME", &r), ("XDG_RUNTIME_DIR", &r), ("CLAUDE_CONFIG_DIR", &claude)]);

            // Register a live Phone relay so phone-input frames are accepted.
            let phone_sock = join(&[&r, "phone.sock"]);
            let _phone_inbox = inbox(&r, |_| Ok(()), Some("phone.sock"), None).unwrap();
            let phone_pid = rustix::process::getppid().map_or(1, |p| p.as_raw_nonzero().get() as u32);
            let phone_row = join(&[&claude, "sessions", &format!("{phone_pid}.json")]);
            fs::write(
                &phone_row,
                json!({
                    "pid": phone_pid,
                    "name": "Phone",
                    "sessionId": random_uuid(),
                    "entrypoint": "asb-relay",
                    "messagingSocketPath": phone_sock,
                    "cwd": r,
                    "status": "idle",
                    "peerProtocol": 1
                })
                .to_string(),
            )
            .unwrap();
            fs::set_permissions(&phone_row, fs::Permissions::from_mode(0o600)).unwrap();

            let cfg = PiRunConfig {
                folder: join(&[&r, "ext"]),
                env,
                home: r.clone(),
                platform: Platform::Linux,
                pid: std::process::id(),
                answer_wait: None,
                handle_signals: false,
            };
            let (mut in_w, in_r) = tokio::io::duplex(8192);
            let (out_w, mut out) = output_sink();
            let sidecar = tokio::task::spawn_local(async move { run_pi_host_io(cfg, in_r, out_w, None).await });

            in_w.write_all(format!("{{\"t\":\"hello\",\"sessionId\":\"{ID}\",\"cwd\":\"{r}\"}}\n").as_bytes())
                .await
                .unwrap();
            assert_eq!(read_json_line(&mut out).await, json!({ "t": "ready" }));
            assert_eq!(read_json_line(&mut out).await, json!({ "t": "status", "receiver": true, "reason": "" }));

            let list = peers(&claude).unwrap();
            let target = list.iter().find(|p| p.session_id == ID).cloned().unwrap();
            let phone_peer = list.iter().find(|p| p.pid == phone_pid).cloned().unwrap();

            // 1. Start an open delivery (holds Bridge's exclusive queue until answered).
            let msg1 = random_uuid();
            let f1 = phone_input_frame(&phone_peer, ID, &msg1, &Units::from("first"));
            assert!(send_frames(&claude, &target, &[f1], SendOptions::default()).await.unwrap());
            let d1 = read_json_line(&mut out).await;
            assert_eq!(d1["t"], "deliver");
            let d1_id = d1["id"].as_str().unwrap().to_owned();

            // 2. While delivery 1 is open, send `idle` then `working`. Neither may wait for the earlier updateRuntime future.
            in_w.write_all(b"{\"t\":\"state\",\"state\":\"idle\"}\n{\"t\":\"state\",\"state\":\"working\"}\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(40)).await;

            // 3. Answer delivery 1, then send a second phone delivery. Because `working` was already applied, it must be `steered`.
            in_w.write_all(format!("{{\"t\":\"delivered\",\"id\":\"{d1_id}\"}}\n").as_bytes()).await.unwrap();
            let msg2 = random_uuid();
            let f2 = phone_input_frame(&phone_peer, ID, &msg2, &Units::from("second"));
            assert!(send_frames(&claude, &target, &[f2], SendOptions::default()).await.unwrap());
            let d2 = read_json_line(&mut out).await;
            assert_eq!(d2["t"], "deliver");
            let d2_id = d2["id"].as_str().unwrap().to_owned();
            in_w.write_all(format!("{{\"t\":\"delivered\",\"id\":\"{d2_id}\"}}\n").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(40)).await;

            in_w.write_all(b"{\"t\":\"call\",\"id\":\"st\",\"tool\":\"status\",\"args\":{}}\n").await.unwrap();
            let st = read_json_line(&mut out).await;
            let body: Value = serde_json::from_str(st["text"].as_str().unwrap()).unwrap();
            assert_eq!(body["runtime"]["status"], "busy");
            let msgs = body["messages"].as_array().unwrap();
            let m2 = msgs.iter().find(|m| m["id"] == msg2).expect("second message in status");
            assert_eq!(m2["status"], "steered", "phone delivery while working must be steered: {m2}");

            in_w.write_all(b"{\"t\":\"shutdown\"}\n").await.unwrap();
            assert_eq!(sidecar.await.unwrap().unwrap(), 0);
        });
    }
}
