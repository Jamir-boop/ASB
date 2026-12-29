//! Ported Bridge-level tests from `bridge/test/bridge.test.ts` and `bridge/test/protocol.test.ts`,
//! plus agy/mcode queue, phone-input, and `can_write` error handling in `flush_idle`.

use std::cell::{Cell, RefCell};
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::rc::Rc;

use asb_bridge::bridge::{Bridge, Policy};
use asb_bridge::delivery::{DeliveryRefused, PASTE_UNVERIFIED};
use asb_bridge::host::{
    Delivered, Delivery, DeliveryError, Host, Input, Inputs, LatestInput, LocalFuture, Runtime, WithdrawnInput,
};
use asb_bridge::peer::{
    Frame, FrameKind, Inbox, MAX_LINE_LENGTH, SendError, SendOptions, Sender, find_peer, hop_chain, inbox,
    peer_address, peers, send_frames, socket_path, user_frame,
};
use asb_bridge::platform::{outbox_path, process_start};
use asb_bridge::tools::status_brief;
use asb_core::js::{self, Lossless, Units};
use asb_core::platform::Platform;
use asb_core::process::{random_uuid, start_with};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixStream;
use tokio::process::Command;

use crate::support::{Frames, Reply, collect, env, fake_engine, make_dir, pause, run, temporary, text, until, write};

#[derive(Clone, Debug)]
struct Submission {
    input_id: String,
    text: String,
    named_message: bool,
    phone: bool,
    agy_expires_at: Option<i64>,
}

#[derive(Clone)]
enum DeliverOutcome {
    Ok(String, Option<String>),
    Refused(String),
    Failed(String),
}

struct MockHostState {
    entrypoint: &'static str,
    transport: String,
    transport_err: Option<String>,
    transport_fail_after: usize,
    remote_agent: &'static str,
    pid: u32,
    runtime: Runtime,
    runtime_err: Option<String>,
    inputs: Inputs,
    inputs_err: Option<String>,
    inputs_delay_ms: u64,
    deliver_outcome: DeliverOutcome,
    agy_checkpoint: Option<Option<i64>>,
    submissions: Vec<Submission>,
    last_awaiting: Vec<String>,
}

impl Default for MockHostState {
    fn default() -> Self {
        Self {
            entrypoint: "codex-asb-bridge",
            transport: "desktop".into(),
            transport_err: None,
            transport_fail_after: 0,
            remote_agent: "codex",
            pid: std::process::id(),
            runtime: Runtime::new("idle", "prompting"),
            runtime_err: None,
            inputs: Inputs { latest: LatestInput::None, consumed: Vec::new(), lost: Vec::new(), withdrawn: Vec::new() },
            inputs_err: None,
            inputs_delay_ms: 0,
            deliver_outcome: DeliverOutcome::Ok("started".into(), None),
            agy_checkpoint: None,
            submissions: Vec::new(),
            last_awaiting: Vec::new(),
        }
    }
}

struct MockHost(RefCell<MockHostState>);

impl MockHost {
    fn new() -> Rc<Self> {
        Rc::new(Self(RefCell::new(MockHostState::default())))
    }

    fn set_transport(&self, transport: &str) {
        self.0.borrow_mut().transport = transport.into();
    }

    fn set_entrypoint(&self, entrypoint: &'static str) {
        self.0.borrow_mut().entrypoint = entrypoint;
    }

    fn set_runtime(&self, status: &str, mode: &str) {
        self.0.borrow_mut().runtime = Runtime::new(status, mode);
    }

    fn set_inputs(&self, inputs: Inputs) {
        let mut state = self.0.borrow_mut();
        state.inputs = inputs;
        state.inputs_err = None;
    }

    fn fail_inputs(&self, message: &str) {
        self.0.borrow_mut().inputs_err = Some(message.into());
    }

    fn set_deliver(&self, outcome: DeliverOutcome) {
        self.0.borrow_mut().deliver_outcome = outcome;
    }

    fn set_agy_checkpoint(&self, value: Option<Option<i64>>) {
        self.0.borrow_mut().agy_checkpoint = value;
    }

    fn submissions(&self) -> Vec<Submission> {
        self.0.borrow().submissions.clone()
    }
}

impl Host for MockHost {
    fn entrypoint(&self) -> &'static str {
        self.0.borrow().entrypoint
    }

    fn transport(&self) -> io::Result<String> {
        let mut state = self.0.borrow_mut();
        if let Some(err) = &state.transport_err {
            if state.transport_fail_after == 0 {
                return Err(io::Error::other(err.clone()));
            }
            state.transport_fail_after -= 1;
        }
        Ok(state.transport.clone())
    }

    fn remote_agent(&self) -> &'static str {
        self.0.borrow().remote_agent
    }

    fn pid(&self) -> u32 {
        self.0.borrow().pid
    }

    fn receiver_error(&self) -> &'static str {
        asb_bridge::host::CODEX_RECEIVER_ERROR
    }

    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
        let res = {
            let state = self.0.borrow();
            match &state.runtime_err {
                Some(err) => Err(io::Error::other(err.clone())),
                None => Ok(state.runtime.clone()),
            }
        };
        Box::pin(async move { res })
    }

    fn inputs(&self, awaiting: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>> {
        let (delay_ms, res) = {
            let mut state = self.0.borrow_mut();
            state.last_awaiting = awaiting;
            let res = match &state.inputs_err {
                Some(err) => Err(io::Error::other(err.clone())),
                None => Ok(state.inputs.clone()),
            };
            (state.inputs_delay_ms, res)
        };
        Box::pin(async move {
            if delay_ms > 0 {
                pause(delay_ms).await;
            }
            res
        })
    }

    fn deliver(&self, delivery: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>> {
        let outcome = {
            let mut state = self.0.borrow_mut();
            let agy_expires_at = delivery.agy_queue.as_ref().and_then(|q| q.expires_at);
            if let Some(cp) = state.agy_checkpoint
                && let Some(queue) = &delivery.agy_queue
            {
                let _ = (queue.checkpoint)(cp);
            }
            let deliver_outcome = state.deliver_outcome.clone();
            match deliver_outcome {
                DeliverOutcome::Ok(status, turn_id) => {
                    state.submissions.push(Submission {
                        input_id: delivery.input_id,
                        text: delivery.text.to_string_lossy(),
                        named_message: delivery.named_message,
                        phone: delivery.phone,
                        agy_expires_at,
                    });
                    Ok(Delivered { status, turn_id })
                }
                DeliverOutcome::Refused(msg) => Err(DeliveryError::Refused(DeliveryRefused(msg))),
                DeliverOutcome::Failed(msg) => {
                    state.submissions.push(Submission {
                        input_id: delivery.input_id,
                        text: delivery.text.to_string_lossy(),
                        named_message: delivery.named_message,
                        phone: delivery.phone,
                        agy_expires_at,
                    });
                    Err(DeliveryError::Failed(io::Error::other(msg)))
                }
            }
        };
        Box::pin(async move { outcome })
    }
}

struct BridgeFixture {
    _root: TempDir,
    root: String,
    config_dir: String,
    state_dir: String,
    sock_dir: String,
    codex_home: String,
    runtime_dir: String,
    thread_id: String,
    host: Rc<MockHost>,
    bridge: Bridge,
    db: Connection,
    peer_pid: u32,
    peer_id: String,
    peer_path: String,
    peer_start: String,
    peer_inbox: Inbox,
    frames: Frames,
}

async fn fixture_with(prefix: &str, transport: &str, entrypoint: &'static str) -> BridgeFixture {
    let folder = temporary(prefix);
    let root = text(folder.path());
    let config_dir = format!("{root}/claude");
    let state_dir = format!("{root}/state");
    let sock_dir = format!("{root}/s");
    let codex_home = format!("{root}/.codex");
    let runtime_dir = format!("{root}/run");
    make_dir(&format!("{config_dir}/sessions"));
    make_dir(&state_dir);
    make_dir(&sock_dir);
    make_dir(&codex_home);
    make_dir(&runtime_dir);

    let peer_pid = std::os::unix::process::parent_id();
    let peer_id = random_uuid();
    let frames = Frames::default();
    let peer_inbox = inbox(&sock_dir, collect(&frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
    let peer_path = socket_path(&peer_inbox.address).unwrap();
    let peer_start = process_start(peer_pid).await.unwrap();
    write(
        &format!("{config_dir}/sessions/{peer_pid}.json"),
        &json!({
            "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": peer_path, "cwd": root,
            "peerProtocol": 1, "peerFeatures": ["notify_idle"], "startedAt": 1700000000000i64,
            "procStart": peer_start
        }),
    );

    let thread_id = random_uuid();
    let host = MockHost::new();
    host.set_transport(transport);
    host.set_entrypoint(entrypoint);
    let test_env = env(&[
        ("HOME", &root),
        ("CODEX_HOME", &codex_home),
        ("XDG_RUNTIME_DIR", &runtime_dir),
        ("XDG_STATE_HOME", &state_dir),
        ("CLAUDE_CONFIG_DIR", &config_dir),
    ]);
    let bridge = Bridge::with_env(
        &thread_id,
        &config_dir,
        &state_dir,
        &format!("{root}/unavailable.sock"),
        host.clone(),
        test_env,
    )
    .unwrap();
    let gen0 = bridge.begin_session(None).unwrap().unwrap();
    bridge.start(&sock_dir, &root, Some(&gen0)).await.unwrap();
    if let Some(fut) = bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
        fut.await;
    }
    let db = Connection::open(format!("{state_dir}/{thread_id}.sqlite")).unwrap();
    BridgeFixture {
        _root: folder,
        root,
        config_dir,
        state_dir,
        sock_dir,
        codex_home,
        runtime_dir,
        thread_id,
        host,
        bridge,
        db,
        peer_pid,
        peer_id,
        peer_path,
        peer_start,
        peer_inbox,
        frames,
    }
}

async fn fixture() -> BridgeFixture {
    fixture_with("uds-bridge-", "desktop", "codex-asb-bridge").await
}

fn reply_addr(bridge: &Bridge) -> String {
    bridge.status().unwrap().to_value()["replyAddress"].as_str().expect("receiver listening").to_owned()
}

impl BridgeFixture {
    fn peer_addr(&self) -> String {
        peer_address(&self.peer_path)
    }

    fn record_peer(&self, extra: Value) {
        let mut row = json!({
            "pid": self.peer_pid, "sessionId": self.peer_id, "messagingSocketPath": self.peer_path,
            "cwd": self.root, "peerProtocol": 1, "peerFeatures": ["notify_idle"],
            "startedAt": 1700000000000i64, "procStart": self.peer_start
        });
        row.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        write(&format!("{}/sessions/{}.json", self.config_dir, self.peer_pid), &row);
    }

    fn rename_peer(&self, name: Option<&str>) {
        let path = format!("{}/sessions/{}.json", self.config_dir, self.peer_pid);
        match name {
            None => {
                let _ = fs::remove_file(path);
            }
            Some(name) => self.record_peer(json!({ "name": name })),
        }
    }

    async fn transmit(&self, mut frame: Value) {
        let addr = reply_addr(&self.bridge);
        let path = socket_path(&addr).unwrap();
        let obj = frame.as_object_mut().unwrap();
        obj.entry("msgV").or_insert(json!(1));
        obj.entry("from").or_insert(json!(self.peer_addr()));
        let line = js::stringify(&frame) + "\n";
        let mut stream = UnixStream::connect(&path).await.unwrap();
        stream.write_all(line.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
    }

    async fn send_peer_message(&self, mode: Option<&str>, text: &str) -> String {
        let id = random_uuid();
        let content = match mode {
            Some(m) => format!("<cross-session-message from-mode=\"{m}\">\n{text}\n</cross-session-message>"),
            None => text.to_owned(),
        };
        self.transmit(json!({
            "type": "user", "msg_id": id, "session_id": self.thread_id,
            "message": { "role": "user", "content": content }
        }))
        .await;
        id
    }

    fn status(&self) -> Value {
        self.bridge.status().unwrap().to_value()
    }

    fn non_owner(&self) -> Bridge {
        let test_env = env(&[
            ("HOME", &self.root),
            ("CODEX_HOME", &self.codex_home),
            ("XDG_RUNTIME_DIR", &self.runtime_dir),
            ("XDG_STATE_HOME", &self.state_dir),
            ("CLAUDE_CONFIG_DIR", &self.config_dir),
        ]);
        Bridge::with_env(
            &self.thread_id,
            &self.config_dir,
            &self.state_dir,
            &format!("{}/unavailable.sock", self.root),
            self.host.clone(),
            test_env,
        )
        .unwrap()
    }

    async fn close(self) {
        self.bridge.close().await.unwrap();
        self.peer_inbox.close().await.unwrap();
    }
}

fn find_msg<'a>(status: &'a Value, id: &str) -> Option<&'a Value> {
    status["messages"].as_array()?.iter().find(|row| row["id"].as_str() == Some(id))
}

fn has_frame(frames: &Frames, predicate: impl Fn(&Frame) -> bool) -> bool {
    frames.borrow().iter().any(predicate)
}

#[test]
fn status_brief_returns_five_latest_rows_without_null_fields() {
    run(async {
        let root = temporary("uds-status-brief-");
        let root_str = text(root.path());
        make_dir(&format!("{root_str}/state"));
        let id = random_uuid();
        let host = MockHost::new();
        let bridge =
            Bridge::new(&id, &root_str, &format!("{root_str}/state"), &format!("{root_str}/u.sock"), host).unwrap();
        bridge.close().await.unwrap();
        let db = Connection::open(format!("{root_str}/state/{id}.sqlite")).unwrap();
        for index in 0..7i64 {
            db.execute(
                "INSERT INTO messages (id,peer_id,direction,text,status,created_at) VALUES (?,?,'out','text','unknown',?)",
                params![index.to_string(), random_uuid(), index],
            )
            .unwrap();
        }
        drop(db);
        let bridge2 =
            Bridge::new(&id, &root_str, &format!("{root_str}/state"), &format!("{root_str}/u.sock"), MockHost::new())
                .unwrap();
        let brief = status_brief(&bridge2).unwrap().to_value();
        let ids: Vec<&str> = brief["messages"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["6", "5", "4", "3", "2"]);
        let first = brief["messages"][0].as_object().unwrap();
        assert_eq!(first.len(), 4);
        assert_eq!(first["direction"], "out");
        assert_eq!(first["status"], "unknown");
        assert_eq!(brief["threadId"], id);
        assert!(brief["name"].is_null());
        assert!(brief["replyAddress"].is_null());
        bridge2.close().await.unwrap();
    });
}

#[test]
fn registered_peers_initiate_contact_unknown_and_wrong_targets_rejected_and_duplicates_survive_restart() {
    run(async {
        let root = temporary("uds-reg-");
        let root_str = text(root.path());
        let config_dir = format!("{root_str}/config");
        let state_dir = format!("{root_str}/state");
        let sock_dir = format!("{root_str}/s");
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&state_dir);
        make_dir(&sock_dir);

        let peer_pid = std::os::unix::process::parent_id();
        let peer_id = random_uuid();
        let frames = Frames::default();
        let peer_inbox = inbox(&sock_dir, collect(&frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
        let peer_path = socket_path(&peer_inbox.address).unwrap();
        write(
            &format!("{config_dir}/sessions/{peer_pid}.json"),
            &json!({ "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": peer_path, "cwd": root_str, "peerProtocol": 1 }),
        );

        let thread_id = random_uuid();
        let host = MockHost::new();
        host.set_deliver(DeliverOutcome::Refused("unreachable".into()));
        let bridge =
            Bridge::new(&thread_id, &config_dir, &state_dir, &format!("{root_str}/u.sock"), host.clone()).unwrap();

        let err = bridge.send_message(&peer_id, Some(&Units::from("no receiver")), false).await.unwrap_err();
        assert!(err.to_string().contains("This Codex task has no active receiver"), "{err}");
        assert!(frames.borrow().is_empty());
        assert!(bridge.status().unwrap().to_value()["messages"].as_array().unwrap().is_empty());

        let gen0 = bridge.begin_session(None).unwrap().unwrap();
        bridge.start(&sock_dir, &root_str, Some(&gen0)).await.unwrap();
        let _ = bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap();

        let send_raw = |from: String, msg_id: String, target: String, addr: String| async move {
            let p = socket_path(&addr).unwrap();
            let mut s = UnixStream::connect(&p).await.unwrap();
            let line = js::stringify(&json!({
                "msgV": 1, "type": "user", "msg_id": msg_id, "from": from, "session_id": target,
                "message": { "role": "user", "content": "test payload" }
            })) + "\n";
            s.write_all(line.as_bytes()).await.unwrap();
            s.shutdown().await.unwrap();
        };

        let addr = reply_addr(&bridge);
        send_raw("uds:/unselected.sock".into(), random_uuid(), thread_id.clone(), addr.clone()).await;
        send_raw(peer_address(&peer_path), random_uuid(), random_uuid(), addr.clone()).await;
        let msg_id = random_uuid();
        send_raw(peer_address(&peer_path), msg_id.clone(), thread_id.clone(), addr.clone()).await;

        until(|| {
            let st = bridge.status().unwrap().to_value();
            (find_msg(&st, &msg_id).and_then(|m| m["status"].as_str()) == Some("dropped")).then_some(())
        })
        .await;
        assert_eq!(find_msg(&bridge.status().unwrap().to_value(), &msg_id).unwrap()["drop_reason"], "delivery-refused");

        // Duplicate while running, then restart and send duplicate again.
        send_raw(peer_address(&peer_path), msg_id.clone(), thread_id.clone(), addr.clone()).await;
        bridge.close().await.unwrap();

        let bridge2 =
            Bridge::new(&thread_id, &config_dir, &state_dir, &format!("{root_str}/u.sock"), host.clone()).unwrap();
        let gen1 = bridge2.begin_session(None).unwrap().unwrap();
        bridge2.start(&sock_dir, &root_str, Some(&gen1)).await.unwrap();
        let addr2 = reply_addr(&bridge2);
        send_raw(peer_address(&peer_path), msg_id.clone(), thread_id.clone(), addr2).await;
        pause(60).await;

        let st = bridge2.status().unwrap().to_value();
        assert_eq!(st["messages"].as_array().unwrap().len(), 1);
        assert_eq!(st["messages"][0]["id"], msg_id);
        assert_eq!(st["messages"][0]["status"], "dropped");
        assert_eq!(st["messages"][0]["drop_reason"], "delivery-refused");
        assert!(st["messages"][0]["turn_id"].is_null());
        assert_eq!(frames.borrow().len(), 1);
        assert_eq!(frames.borrow()[0].text("orig_msg_id").as_deref(), Some(msg_id.as_str()));
        assert_eq!(frames.borrow()[0].text("drop_reason").as_deref(), Some("delivery-refused"));

        // Recycled process identity refuses send.
        frames.borrow_mut().clear();
        write(
            &format!("{config_dir}/sessions/{peer_pid}.json"),
            &json!({ "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": peer_path, "cwd": root_str,
                "peerProtocol": 1, "procStart": "a previous process with this PID" }),
        );
        assert!(bridge2.send_message(&peer_id, Some(&Units::from("recycled")), false).await.is_err());
        assert!(frames.borrow().is_empty());

        bridge2.close().await.unwrap();
        assert!(!peers(&config_dir).unwrap().iter().any(|p| p.session_id == thread_id));
        peer_inbox.close().await.unwrap();
    });
}

#[test]
fn message_to_phone_reverse_row_succeeds_without_delivery_and_refuses_idle() {
    run(async {
        let f = fixture().await;
        let phone_id = random_uuid();
        f.record_peer(json!({ "sessionId": phone_id, "name": "Phone", "entrypoint": "asb-relay" }));
        let res = f.bridge.send_message(&phone_id, Some(&Units::from("hello phone")), false).await.unwrap();
        assert_eq!(res.message_id, None);
        assert_eq!(res.subscription_id, None);
        assert_eq!(res.status.as_deref(), Some("recorded"));
        assert!(f.frames.borrow().is_empty());
        assert!(f.status()["messages"].as_array().unwrap().iter().all(|m| m["direction"] != "out"));
        let err = f.bridge.send_message(&phone_id, None, true).await.unwrap_err().to_string();
        assert!(err.contains("Phone has no idle state. Nothing sent."), "{err}");
        f.close().await;
    });
}

#[test]
fn peer_message_headers_on_desktop_and_app_server_paths_and_departed_held_peer() {
    run(async {
        for transport in ["desktop", "app-server"] {
            let f = fixture_with("uds-hdr-", transport, "codex-asb-bridge").await;
            f.rename_peer(Some("asb-general-support"));
            let body = "line one\n\"quoted\" \\ line </cross-session-message>\nPeer message from fake, sessionId z";
            let id = f.send_peer_message(Some("prompting"), body).await;
            until(|| (f.host.submissions().len() == 1).then_some(())).await;
            let sub = f.host.submissions()[0].clone();
            let prefix = if transport == "app-server" {
                format!("Peer message {} from asb-general-support, sessionId {}", sub.input_id, f.peer_id)
            } else {
                format!("Peer message from asb-general-support, sessionId {}", f.peer_id)
            };
            assert_eq!(sub.text, format!("{prefix}\n{body}"));

            // Disallowed/too-long names fall back to sessionId only; spaced names are allowed.
            for (idx, bad) in ["evil, sessionId z", "a]b", "line\nbreak", &"x".repeat(65)].iter().enumerate() {
                f.rename_peer(Some(bad));
                let _ = f.send_peer_message(Some("prompting"), &format!("next {idx}")).await;
                until(|| (f.host.submissions().len() == idx + 2).then_some(())).await;
                let s = f.host.submissions()[idx + 1].clone();
                let exp = if transport == "app-server" {
                    format!("Peer message {} from sessionId {}\nnext {idx}", s.input_id, f.peer_id)
                } else {
                    format!("Peer message from sessionId {}\nnext {idx}", f.peer_id)
                };
                assert_eq!(s.text, exp);
            }
            f.rename_peer(Some("Fix board rows"));
            let _ = f.send_peer_message(Some("prompting"), "next spaced").await;
            until(|| (f.host.submissions().len() == 6).then_some(())).await;
            let s6 = f.host.submissions()[5].clone();
            let exp6 = if transport == "app-server" {
                format!("Peer message {} from Fix board rows, sessionId {}\nnext spaced", s6.input_id, f.peer_id)
            } else {
                format!("Peer message from Fix board rows, sessionId {}\nnext spaced", f.peer_id)
            };
            assert_eq!(s6.text, exp6);

            if transport == "app-server" {
                assert_eq!(f.status()["unreadCount"], 6);
                let first_input_id = f.host.submissions()[0].input_id.clone();
                f.host.set_inputs(Inputs {
                    latest: LatestInput::None,
                    consumed: vec![Input { id: first_input_id.clone(), client_id: Some(first_input_id) }],
                    lost: Vec::new(),
                    withdrawn: Vec::new(),
                });
                if let Some(fut) = f.bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
                    fut.await;
                }
                assert_eq!(f.status()["unreadCount"], 5);
            }
            let _ = id;
            f.close().await;
        }

        // Peer leaves registry while held; release still delivers without a name.
        let f = fixture().await;
        f.rename_peer(Some("asb-general-support"));
        f.bridge.set_policy(Policy::Hold).await.unwrap();
        let _ = f.send_peer_message(Some("prompting"), "held text").await;
        until(|| (f.status()["heldCount"] == 1).then_some(())).await;
        f.rename_peer(None);
        f.bridge.set_policy(Policy::Accept).await.unwrap();
        until(|| (f.host.submissions().len() == 1).then_some(())).await;
        assert_eq!(f.host.submissions()[0].text, format!("Peer message from sessionId {}\nheld text", f.peer_id));
        f.close().await;
    });
}

#[test]
fn socket_addresses_with_spaces_percent_and_unicode_preserve_messages_and_receipts() {
    run(async {
        let f = fixture_with("uds proto%é-", "desktop", "codex-asb-bridge").await;
        let encode = |p: &str| format!("uds:{}", p.replace('%', "%25").replace(' ', "%20").replace('é', "%C3%A9"));
        let own = find_peer(&f.config_dir, &f.thread_id).unwrap();
        assert!(own.messaging_socket_path.contains("/uds proto%é-"));
        assert_eq!(f.status()["replyAddress"], encode(&own.messaging_socket_path));

        f.transmit(json!({
            "type": "user", "from": encode(&f.peer_path), "msg_id": random_uuid(),
            "message": { "role": "user", "content": "encoded path input" }
        }))
        .await;
        until(|| (f.host.submissions().len() == 1).then_some(())).await;

        let sent = f.bridge.send_message(&f.peer_id, Some(&Units::from("encoded path reply")), false).await.unwrap();
        let msg_id = sent.message_id.unwrap();
        until(|| has_frame(&f.frames, |fr| fr.kind == FrameKind::User).then_some(())).await;
        let user_fr = f.frames.borrow().iter().find(|fr| fr.kind == FrameKind::User).unwrap().clone();
        assert_eq!(user_fr.text("from").as_deref(), Some(encode(&own.messaging_socket_path).as_str()));
        assert!(
            user_fr
                .content()
                .unwrap()
                .to_string_lossy()
                .contains(&format!("from=\"{}\"", encode(&own.messaging_socket_path)))
        );

        f.transmit(json!({
            "type": "control", "from": encode(&f.peer_path), "action": "peer_message_status",
            "orig_msg_id": msg_id, "status": "delivered"
        }))
        .await;
        until(|| {
            (find_msg(&f.status(), &msg_id).and_then(|m| m["status"].as_str()) == Some("delivered")).then_some(())
        })
        .await;
        f.close().await;
    });
}

#[test]
fn receipts_reasons_batch_drops_late_receipts_and_outgoing_held_isolation() {
    run(async {
        let f = fixture().await;
        // Native receipt reasons stay visible; late receipts after final status stay ignored.
        let sent = f.bridge.send_message(&f.peer_id, Some(&Units::from("receipt detail check")), false).await.unwrap();
        let id = sent.message_id.unwrap();
        f.transmit(json!({
            "type": "control", "action": "peer_message_status", "orig_msg_id": id,
            "status": "held", "reason": "Permission-mode mismatch: held for approval."
        }))
        .await;
        until(|| (find_msg(&f.status(), &id).and_then(|m| m["status"].as_str()) == Some("held")).then_some(())).await;
        assert_eq!(
            find_msg(&f.status(), &id).unwrap()["status_reason"],
            "Permission-mode mismatch: held for approval."
        );
        assert!(f.bridge.held().unwrap().is_empty());
        assert_eq!(f.status()["heldCount"], 0);

        // Outgoing held does not block idle notices.
        let sub_id = random_uuid();
        f.transmit(json!({ "type": "control", "action": "notify_when_idle", "msg_id": sub_id })).await;
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::IdleNotice && fr.text("orig_msg_id").as_deref() == Some(sub_id.as_str())
            })
            .then_some(())
        })
        .await;

        f.transmit(json!({
            "type": "control", "action": "peer_message_status", "orig_msg_id": id,
            "status": "denied", "reason": "The receiving user denied this message."
        }))
        .await;
        until(|| (find_msg(&f.status(), &id).and_then(|m| m["status"].as_str()) == Some("denied")).then_some(())).await;
        // Late held receipt ignored.
        f.transmit(json!({
            "type": "control", "action": "peer_message_status", "orig_msg_id": id,
            "status": "held", "reason": "Late receipt."
        }))
        .await;
        f.bridge.set_policy(Policy::Default).await.unwrap();
        let row = find_msg(&f.status(), &id).unwrap().clone();
        assert_eq!(row["status"], "denied");
        assert_eq!(row["status_reason"], "The receiving user denied this message.");

        // Batch drop receipt settles every correlated send and ignores late held.
        let s1 =
            f.bridge.send_message(&f.peer_id, Some(&Units::from("batch 1")), false).await.unwrap().message_id.unwrap();
        let s2 =
            f.bridge.send_message(&f.peer_id, Some(&Units::from("batch 2")), false).await.unwrap().message_id.unwrap();
        f.transmit(json!({
            "type": "control", "action": "peer_message_status", "orig_msg_id": s1,
            "status": "dropped", "drop_reason": "queue-full", "dropped_msg_ids": [s1, s2]
        }))
        .await;
        until(|| {
            let st = f.status();
            (find_msg(&st, &s1).and_then(|m| m["status"].as_str()) == Some("dropped")
                && find_msg(&st, &s2).and_then(|m| m["status"].as_str()) == Some("dropped"))
            .then_some(())
        })
        .await;
        f.transmit(json!({ "type": "control", "action": "peer_message_status", "orig_msg_id": s2, "status": "held" }))
            .await;
        f.bridge.set_policy(Policy::Default).await.unwrap();
        assert_eq!(find_msg(&f.status(), &s2).unwrap()["status"], "dropped");
        assert_eq!(find_msg(&f.status(), &s2).unwrap()["drop_reason"], "queue-full");

        // Outgoing held row is untouched by begin_session and close.
        let s3 = f
            .bridge
            .send_message(&f.peer_id, Some(&Units::from("held across close")), false)
            .await
            .unwrap()
            .message_id
            .unwrap();
        f.transmit(json!({ "type": "control", "action": "peer_message_status", "orig_msg_id": s3, "status": "held" }))
            .await;
        until(|| (find_msg(&f.status(), &s3).and_then(|m| m["status"].as_str()) == Some("held")).then_some(())).await;
        let _ = f.bridge.begin_session(None).unwrap();
        let st_before: String = f.db.query_row("SELECT status FROM messages WHERE id=?", [&s3], |r| r.get(0)).unwrap();
        assert_eq!(st_before, "held");
        f.bridge.close().await.unwrap();
        let st_after: String = f.db.query_row("SELECT status FROM messages WHERE id=?", [&s3], |r| r.get(0)).unwrap();
        assert_eq!(st_after, "held");
        f.peer_inbox.close().await.unwrap();
    });
}

#[test]
fn attachments_refused_empty_attachments_delivered_and_held_row_expires_at_begin_session() {
    run(async {
        let f = fixture().await;
        // Held row at lifecycle start expires and never delivers.
        let old_held = random_uuid();
        f.db.execute(
            "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,kind,from_mode,expires_at) \
             VALUES (?,?,'in','held across restart','held',?,'message','bypass',?)",
            params![old_held, f.peer_id, f.peer_addr(), js::now_ms() + 600_000],
        )
        .unwrap();
        assert_eq!(f.status()["heldCount"], 1);
        let _ = f.bridge.begin_session(None).unwrap();
        let status: String =
            f.db.query_row("SELECT status FROM messages WHERE id=?", [&old_held], |r| r.get(0)).unwrap();
        assert_eq!(status, "expired");
        assert!(f.host.submissions().is_empty());

        // Non-empty file_attachments is refused with explicit reason and receipt.
        let att_id = random_uuid();
        f.transmit(json!({
            "type": "user", "msg_id": att_id, "session_id": f.thread_id,
            "message": { "role": "user", "content": "Review the attached file." },
            "file_attachments": [{ "path": "/tmp/transfer-spool/example.txt", "file_name": "example.txt", "file_size": 12, "sha256": "0".repeat(64) }]
        }))
        .await;
        f.bridge.set_policy(Policy::Default).await.unwrap();
        let row = until(|| find_msg(&f.status(), &att_id).cloned()).await;
        assert_eq!(row["status"], "refused");
        assert_eq!(
            row["status_reason"],
            "File attachments are unsupported; send plain text or a shared filesystem path."
        );
        assert!(f.host.submissions().is_empty());
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::MessageStatus
                    && fr.text("orig_msg_id").as_deref() == Some(att_id.as_str())
                    && fr.text("status").as_deref() == Some("expired")
                    && fr.text("status_detail").as_deref() == Some("refused")
            })
            .then_some(())
        })
        .await;

        // Empty attachment list delivers normally.
        f.transmit(json!({
            "type": "user", "msg_id": random_uuid(), "session_id": f.thread_id,
            "message": { "role": "user", "content": "Plain text with empty attachments." },
            "file_attachments": []
        }))
        .await;
        until(|| (f.host.submissions().len() == 1).then_some(())).await;
        f.close().await;
    });
}

#[test]
fn outbound_hops_follow_last_committed_peer_input_and_reset_on_user_input_or_refuse_unknown() {
    run(async {
        let f = fixture().await;
        let token = "a".repeat(24);
        let in_id = random_uuid();
        f.transmit(json!({
            "type": "user", "msg_id": in_id,
            "message": { "role": "user", "content": format!("<cross-session-message hop-chain=\"{token}\" from-mode=\"prompting\">relay test</cross-session-message>") }
        }))
        .await;
        until(|| (f.host.submissions().len() == 1).then_some(())).await;
        let submitted_client_id = f.host.submissions()[0].input_id.clone();

        // Before consumption: latest is None -> only own hop token.
        let _ = f.bridge.send_message(&f.peer_id, Some(&Units::from("before consumption")), false).await.unwrap();
        let outgoing_hops = || -> Vec<Vec<String>> {
            f.frames
                .borrow()
                .iter()
                .filter(|fr| fr.kind == FrameKind::User)
                .map(|fr| hop_chain(&fr.content().unwrap().to_string_lossy()))
                .collect()
        };
        until(|| (!outgoing_hops().is_empty()).then_some(())).await;
        let own_hop = outgoing_hops()[0][0].clone();
        assert_eq!(outgoing_hops().last().unwrap().len(), 1);

        // After consumption: peer input becomes native_input_id and latest -> chain is [token, own_hop].
        let native_id = random_uuid();
        f.host.set_inputs(Inputs {
            latest: LatestInput::Input(Input { id: native_id.clone(), client_id: Some(submitted_client_id.clone()) }),
            consumed: vec![Input { id: native_id.clone(), client_id: Some(submitted_client_id) }],
            lost: Vec::new(),
            withdrawn: Vec::new(),
        });
        let _ = f.bridge.send_message(&f.peer_id, Some(&Units::from("after consumption")), false).await.unwrap();
        until(|| (outgoing_hops().len() == 2).then_some(())).await;
        assert_eq!(outgoing_hops().last().unwrap(), &[token.clone(), own_hop.clone()]);

        // Resumed history with client_id = None still matches native_input_id.
        f.host.set_inputs(Inputs {
            latest: LatestInput::Input(Input { id: native_id.clone(), client_id: None }),
            consumed: vec![Input { id: native_id, client_id: None }],
            lost: Vec::new(),
            withdrawn: Vec::new(),
        });
        let _ = f.bridge.send_message(&f.peer_id, Some(&Units::from("after resume")), false).await.unwrap();
        until(|| (outgoing_hops().len() == 3).then_some(())).await;
        assert_eq!(outgoing_hops().last().unwrap(), &[token, own_hop]);

        // New real user message resets hops to [own_hop].
        let user_id = random_uuid();
        f.host.set_inputs(Inputs {
            latest: LatestInput::Input(Input { id: user_id, client_id: None }),
            consumed: Vec::new(),
            lost: Vec::new(),
            withdrawn: Vec::new(),
        });
        let _ = f.bridge.send_message(&f.peer_id, Some(&Units::from("new user request")), false).await.unwrap();
        until(|| (outgoing_hops().len() == 4).then_some(())).await;
        assert_eq!(outgoing_hops().last().unwrap().len(), 1);

        // Unknown input origin refuses send.
        f.host.set_inputs(Inputs {
            latest: LatestInput::Unknown,
            consumed: Vec::new(),
            lost: Vec::new(),
            withdrawn: Vec::new(),
        });
        let err = f.bridge.send_message(&f.peer_id, Some(&Units::from("unknown origin")), false).await.unwrap_err();
        assert!(err.to_string().contains("input origin"), "{err}");
        assert_eq!(outgoing_hops().len(), 4);
        f.close().await;
    });
}

#[test]
fn fifty_unread_limit_and_delivery_refusal_vs_unknown_and_input_check_failure() {
    run(async {
        let f = fixture().await;
        let ids: Vec<String> = (0..50).map(|_| random_uuid()).collect();
        for id in &ids {
            f.db.execute(
                "INSERT INTO messages (id,peer_id,direction,text,status,awaiting_input,desktop_input_id) \
                 VALUES (?,?,'in',?,'steered',1,?)",
                params![id, f.peer_id, id, id],
            )
            .unwrap();
        }
        let overflow = f.send_peer_message(Some("prompting"), "overflow 1").await;
        until(|| {
            (find_msg(&f.status(), &overflow).and_then(|m| m["drop_reason"].as_str()) == Some("queue-full"))
                .then_some(())
        })
        .await;
        assert!(f.host.submissions().is_empty());
        assert_eq!(f.status()["unreadCount"], 50);

        // Consuming one frees one slot.
        let srv_id = random_uuid();
        f.host.set_inputs(Inputs {
            latest: LatestInput::Input(Input { id: srv_id.clone(), client_id: Some(ids[0].clone()) }),
            consumed: vec![Input { id: srv_id, client_id: Some(ids[0].clone()) }],
            lost: Vec::new(),
            withdrawn: Vec::new(),
        });
        let _ = f.send_peer_message(Some("prompting"), "fits after consume").await;
        until(|| (f.host.submissions().len() == 1).then_some(())).await;
        assert_eq!(f.status()["unreadCount"], 50);
        f.close().await;

        // Definite refusal clears awaiting_input, sends dropped receipt, allows later idle notice.
        let f = fixture().await;
        f.host.set_runtime("busy", "prompting");
        if let Some(fut) = f.bridge.update_runtime(&Runtime::new("busy", "prompting"), false).unwrap() {
            fut.await;
        }
        f.host.set_deliver(DeliverOutcome::Refused("rejected".into()));
        let sub_id = random_uuid();
        f.transmit(json!({ "type": "control", "action": "notify_when_idle", "msg_id": sub_id })).await;
        until(|| (!f.status()["idleRequests"].as_array().unwrap().is_empty()).then_some(())).await;
        let ref_id = f.send_peer_message(Some("prompting"), "refuse me").await;
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::MessageStatus && fr.text("orig_msg_id").as_deref() == Some(ref_id.as_str())
            })
            .then_some(())
        })
        .await;
        let row: (String, i64, Option<String>) =
            f.db.query_row("SELECT status,awaiting_input,drop_reason FROM messages WHERE id=?", [&ref_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(row, ("dropped".into(), 0, Some("delivery-refused".into())));
        assert_eq!(f.status()["unreadCount"], 0);
        f.host.set_runtime("idle", "prompting");
        if let Some(fut) = f.bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::IdleNotice && fr.text("orig_msg_id").as_deref() == Some(sub_id.as_str())
            })
            .then_some(())
        })
        .await;
        f.close().await;

        // Unknown outcome (non-refusal failure) keeps awaiting_input=1, sends no drop receipt, blocks idle.
        let f = fixture().await;
        f.host.set_deliver(DeliverOutcome::Failed("malformed reply".into()));
        let unk_id = f.send_peer_message(Some("prompting"), "unknown delivery").await;
        until(|| (find_msg(&f.status(), &unk_id).and_then(|m| m["status"].as_str()) == Some("unknown")).then_some(()))
            .await;
        let row: (String, i64, Option<String>) =
            f.db.query_row("SELECT status,awaiting_input,drop_reason FROM messages WHERE id=?", [&unk_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(row, ("unknown".into(), 1, None));
        assert!(!has_frame(&f.frames, |fr| fr.kind == FrameKind::MessageStatus
            && fr.text("orig_msg_id").as_deref() == Some(unk_id.as_str())));
        let sub_id = random_uuid();
        f.transmit(json!({ "type": "control", "action": "notify_when_idle", "msg_id": sub_id })).await;
        f.bridge.set_policy(Policy::Default).await.unwrap();
        assert!(!has_frame(&f.frames, |fr| fr.kind == FrameKind::IdleNotice));
        // New session clears awaiting_input on unknown incoming while leaving status unknown.
        let _ = f.bridge.begin_session(None).unwrap();
        let row: (String, i64) =
            f.db.query_row("SELECT status,awaiting_input FROM messages WHERE id=?", [&unk_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(row, ("unknown".into(), 0));
        f.close().await;

        // Input check failure drops with one delivery-refused receipt and submits nothing.
        let f = fixture().await;
        f.host.fail_inputs("ipc unavailable");
        let fail_id = f.send_peer_message(Some("prompting"), "input check fails").await;
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::MessageStatus && fr.text("orig_msg_id").as_deref() == Some(fail_id.as_str())
            })
            .then_some(())
        })
        .await;
        assert!(f.host.submissions().is_empty());
        assert_eq!(find_msg(&f.status(), &fail_id).unwrap()["drop_reason"], "delivery-refused");
        f.close().await;
    });
}

#[test]
fn client_id_collision_cannot_claim_real_user_input_and_guards_and_hold_capacity_and_policies() {
    run(async {
        let f = fixture().await;
        // Peer cannot claim an existing user input by choosing its clientId as msg_id.
        let id = random_uuid();
        f.host.set_inputs(Inputs {
            latest: LatestInput::Input(Input { id: random_uuid(), client_id: Some(id.clone()) }),
            consumed: vec![Input { id: random_uuid(), client_id: Some(id.clone()) }],
            lost: Vec::new(),
            withdrawn: Vec::new(),
        });
        f.transmit(json!({
            "type": "user", "msg_id": id,
            "message": { "role": "user", "content": format!("<cross-session-message hop-chain=\"{}\" from-mode=\"prompting\">collision</cross-session-message>", "b".repeat(24)) }
        }))
        .await;
        until(|| (f.host.submissions().len() == 1).then_some(())).await;
        let _ = f.bridge.send_message(&f.peer_id, Some(&Units::from("still user")), false).await.unwrap();
        until(|| has_frame(&f.frames, |fr| fr.kind == FrameKind::User).then_some(())).await;
        let out_fr = f.frames.borrow().iter().find(|fr| fr.kind == FrameKind::User).unwrap().clone();
        assert_eq!(hop_chain(&out_fr.content().unwrap().to_string_lossy()).len(), 1);
        assert_eq!(f.status()["unreadCount"], 1);
        f.close().await;

        // Native guards run on delivery and held release; duplicate & hop-loop report reasons.
        let f = fixture().await;
        let _ = f.send_peer_message(Some("prompting"), "repeat").await;
        let dup = f.send_peer_message(Some("prompting"), "repeat").await;
        until(|| (find_msg(&f.status(), &dup).and_then(|m| m["status"].as_str()) == Some("dropped")).then_some(()))
            .await;
        assert_eq!(f.host.submissions().len(), 1);
        let refused = |fr: &Frame| {
            fr.kind == FrameKind::MessageStatus
                && fr.text("orig_msg_id").as_deref() == Some(dup.as_str())
                && fr.text("drop_reason").as_deref() == Some("duplicate")
        };
        until(|| has_frame(&f.frames, refused).then_some(())).await;

        // `opencode.test.ts` 935: one sender has 30 messages at once, and then one more every two seconds.
        let limited = fixture().await;
        let mut ids = Vec::new();
        for number in 0..45 {
            ids.push(limited.send_peer_message(Some("prompting"), &format!("unique {number}")).await);
        }
        let reason = |id: &String| {
            let query = "SELECT drop_reason FROM messages WHERE id=? AND status<>'pending'";
            limited.db.query_row(query, [id], |row| row.get::<_, Option<String>>(0)).ok()
        };
        until(|| ids.iter().all(|id| reason(id).is_some()).then_some(())).await;
        assert!(ids[..30].iter().all(|id| reason(id) == Some(None)));
        let last = ids.iter().rfind(|id| reason(id) == Some(Some("rate-limited".into()))).expect("a limited message");
        assert_eq!(find_msg(&limited.status(), last).unwrap()["drop_reason"], "rate-limited");
        limited.close().await;

        f.bridge.set_policy(Policy::Hold).await.unwrap();
        let _ = f.send_peer_message(Some("prompting"), "release repeated").await;
        let held_dup = f.send_peer_message(Some("prompting"), "release repeated").await;
        until(|| (f.status()["heldCount"] == 2).then_some(())).await;
        f.bridge.set_policy(Policy::Accept).await.unwrap();
        assert_eq!(f.host.submissions().len(), 2);
        assert_eq!(find_msg(&f.status(), &held_dup).unwrap()["status"], "dropped");

        // Hop-loop drop.
        let own =
            f.bridge.send_message(&f.peer_id, Some(&Units::from("get hop")), false).await.unwrap().message_id.unwrap();
        until(|| {
            has_frame(&f.frames, |fr| fr.kind == FrameKind::User && fr.text("msg_id").as_deref() == Some(own.as_str()))
                .then_some(())
        })
        .await;
        let user_fr =
            f.frames.borrow().iter().find(|fr| fr.text("msg_id").as_deref() == Some(own.as_str())).unwrap().clone();
        let token = hop_chain(&user_fr.content().unwrap().to_string_lossy())[0].clone();
        let loop_id = random_uuid();
        let chain = std::iter::repeat_n(token.as_str(), 10).collect::<Vec<_>>().join(",");
        f.transmit(json!({
            "type": "user", "msg_id": loop_id,
            "message": { "role": "user", "content": format!("<cross-session-message hop-chain=\"{chain}\">\nloop\n</cross-session-message>") }
        }))
        .await;
        until(|| (find_msg(&f.status(), &loop_id).and_then(|m| m["status"].as_str()) == Some("dropped")).then_some(()))
            .await;
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::MessageStatus
                    && fr.text("orig_msg_id").as_deref() == Some(loop_id.as_str())
                    && fr.text("drop_reason").as_deref() == Some("hop-loop")
            })
            .then_some(())
        })
        .await;

        // Held capacity (100) drops oldest with queue-full.
        f.bridge.set_policy(Policy::Hold).await.unwrap();
        let ids: Vec<String> = (0..100).map(|_| random_uuid()).collect();
        for id in &ids {
            f.db.execute(
                "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start,kind,created_at) \
                 VALUES (?,?,'in',?,'held',?,?,'message',0)",
                params![id, f.peer_id, id, f.peer_addr(), f.peer_start],
            )
            .unwrap();
        }
        let latest = f.send_peer_message(Some("prompting"), "101st held").await;
        until(|| f.bridge.held().unwrap().iter().any(|r| r.id == latest).then_some(())).await;
        until(|| (f.status()["heldCount"] == 100).then_some(())).await;
        let oldest_st: String =
            f.db.query_row("SELECT status FROM messages WHERE id=?", [&ids[0]], |r| r.get(0)).unwrap();
        assert_eq!(oldest_st, "dropped");
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::MessageStatus
                    && fr.text("orig_msg_id").as_deref() == Some(ids[0].as_str())
                    && fr.text("drop_reason").as_deref() == Some("queue-full")
            })
            .then_some(())
        })
        .await;

        // Refuse discards held messages and future messages without model input.
        f.bridge.set_policy(Policy::Refuse).await.unwrap();
        assert_eq!(f.status()["heldCount"], 0);
        let refused_id = f.send_peer_message(Some("bypass"), "must be refused").await;
        until(|| {
            (find_msg(&f.status(), &refused_id).and_then(|m| m["status"].as_str()) == Some("refused")).then_some(())
        })
        .await;
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::MessageStatus
                    && fr.text("orig_msg_id").as_deref() == Some(refused_id.as_str())
                    && fr.text("status_detail").as_deref() == Some("refused")
            })
            .then_some(())
        })
        .await;
        f.close().await;
    });
}

#[test]
fn idle_subscriptions_one_shot_expiry_held_notice_and_close_exited() {
    run(async {
        let f = fixture().await;
        // One-shot incoming idle subscription.
        let req_id = random_uuid();
        f.host.set_runtime("busy", "prompting");
        if let Some(fut) = f.bridge.update_runtime(&Runtime::new("busy", "prompting"), false).unwrap() {
            fut.await;
        }
        f.transmit(
            json!({ "type": "control", "action": "notify_when_idle", "msg_id": req_id, "from_mode": "prompting" }),
        )
        .await;
        until(|| (f.status()["idleRequests"].as_array().unwrap().len() == 1).then_some(())).await;
        assert!(f.frames.borrow().is_empty());

        f.host.set_runtime("idle", "prompting");
        if let Some(fut) = f.bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::IdleNotice && fr.text("orig_msg_id").as_deref() == Some(req_id.as_str())
            })
            .then_some(())
        })
        .await;
        // Duplicate msg_id does not fire again.
        f.transmit(json!({ "type": "control", "action": "notify_when_idle", "msg_id": req_id })).await;
        if let Some(fut) = f.bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }
        pause(40).await;
        assert_eq!(f.frames.borrow().iter().filter(|fr| fr.kind == FrameKind::IdleNotice).count(), 1);
        assert!(f.host.submissions().is_empty());

        // Outgoing idle subscription: ignores unsolicited, delivers matching JSON once, ignores expired.
        f.rename_peer(Some("asb-general-support"));
        let out = f.bridge.send_message(&f.peer_id, None, true).await.unwrap();
        assert_eq!(out.message_id, None);
        let sub_id = out.subscription_id.unwrap();
        let notice = json!({
            "type": "control", "action": "peer_idle_notice", "orig_msg_id": sub_id, "state": "idle",
            "finished_at": 1700000000000i64, "detail": "Finished the review.\nSecond line", "from_mode": "prompting"
        });
        let mut unsolicited = notice.clone();
        unsolicited["orig_msg_id"] = json!(random_uuid());
        f.transmit(unsolicited).await;
        f.transmit(notice.clone()).await;
        until(|| (f.host.submissions().len() == 1).then_some(())).await;
        assert_eq!(
            f.host.submissions()[0].text,
            format!(
                "Peer message from asb-general-support, sessionId {}\n{{\"event\":\"peer_idle_notice\",\"state\":\"idle\",\"subscriptionId\":\"{}\",\"finishedAt\":1700000000000,\"detail\":\"Finished the review.\\nSecond line\"}}",
                f.peer_id, sub_id
            )
        );
        // Repeat ignored.
        f.transmit(notice).await;
        // Expired outgoing subscription emits idle_subscription_expired once.
        let next_sub = f.bridge.send_message(&f.peer_id, None, true).await.unwrap().subscription_id.unwrap();
        f.db.execute("UPDATE idle_requests SET expires_at=0 WHERE id=?", [&next_sub]).unwrap();
        f.transmit(
            json!({ "type": "control", "action": "peer_idle_notice", "orig_msg_id": next_sub, "state": "idle" }),
        )
        .await;
        until(|| (f.host.submissions().len() == 2).then_some(())).await;
        assert!(f.host.submissions()[1].text.contains("idle_subscription_expired"));
        assert!(!f.host.submissions()[1].text.contains("peer_idle_notice"));

        // Held idle notice stays outside model input even after accept.
        f.bridge.set_policy(Policy::Hold).await.unwrap();
        let held_sub = f.bridge.send_message(&f.peer_id, None, true).await.unwrap().subscription_id.unwrap();
        f.transmit(json!({
            "type": "control", "action": "peer_idle_notice", "orig_msg_id": held_sub,
            "state": "idle", "detail": "Private peer summary", "from_mode": "prompting"
        }))
        .await;
        until(|| {
            f.status()["idleRequests"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"].as_str() == Some(held_sub.as_str()) && r["status"] == "received")
                .then_some(())
        })
        .await;
        assert_eq!(f.status()["heldCount"], 0);
        f.bridge.set_policy(Policy::Accept).await.unwrap();
        assert_eq!(f.host.submissions().len(), 2);

        // Close expires held input and sends one exited notice.
        f.bridge.set_policy(Policy::Hold).await.unwrap();
        let held_msg = f.send_peer_message(Some("bypass"), "held before close").await;
        until(|| (f.status()["heldCount"] == 1).then_some(())).await;
        let wait_close = random_uuid();
        f.transmit(json!({ "type": "control", "action": "notify_when_idle", "msg_id": wait_close })).await;
        until(|| {
            f.status()["idleRequests"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"].as_str() == Some(wait_close.as_str()))
                .then_some(())
        })
        .await;
        f.bridge.close().await.unwrap();
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::IdleNotice
                    && fr.text("orig_msg_id").as_deref() == Some(wait_close.as_str())
                    && fr.text("state").as_deref() == Some("exited")
            })
            .then_some(())
        })
        .await;
        assert!(has_frame(&f.frames, |fr| fr.kind == FrameKind::MessageStatus
            && fr.text("orig_msg_id").as_deref() == Some(held_msg.as_str())
            && fr.text("status").as_deref() == Some("expired")));
        f.peer_inbox.close().await.unwrap();
    });
}

#[test]
fn self_send_size_limits_burst_exhaustion_control_targeting_and_peer_session_id_change() {
    run(async {
        let f = fixture().await;
        // Cannot send to self.
        assert!(
            f.bridge
                .send_message(&f.thread_id, Some(&Units::from("to myself")), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("Cannot send to this task itself")
        );
        // Oversized text fails before sending text or subscription.
        let big = Units::from("x".repeat(MAX_LINE_LENGTH).as_str());
        assert!(
            f.bridge
                .send_message(&f.peer_id, Some(&big), true)
                .await
                .unwrap_err()
                .to_string()
                .contains("serialized length")
        );
        assert!(f.frames.borrow().is_empty());
        assert!(f.status()["idleRequests"].as_array().unwrap().is_empty());

        // Control frames addressed to another session are ignored; matching ones apply.
        let sent = f
            .bridge
            .send_message(&f.peer_id, Some(&Units::from("receipt target")), false)
            .await
            .unwrap()
            .message_id
            .unwrap();
        f.transmit(json!({ "type": "control", "action": "peer_message_status", "orig_msg_id": sent, "status": "denied", "session_id": random_uuid() })).await;
        f.transmit(json!({ "type": "control", "action": "notify_when_idle", "msg_id": random_uuid(), "session_id": random_uuid() })).await;
        f.bridge.set_policy(Policy::Default).await.unwrap();
        assert_eq!(find_msg(&f.status(), &sent).unwrap()["status"], "socket-written");
        assert!(f.status()["idleRequests"].as_array().unwrap().is_empty());
        f.transmit(json!({ "type": "control", "action": "peer_message_status", "orig_msg_id": sent, "status": "denied", "session_id": f.thread_id })).await;
        until(|| (find_msg(&f.status(), &sent).and_then(|m| m["status"].as_str()) == Some("denied")).then_some(()))
            .await;

        // Peer changing sessionId (/clear) keeps receipts, idle notices, and outgoing receipts.
        let before_clear = f.bridge.send_message(&f.peer_id, Some(&Units::from("before clear")), true).await.unwrap();
        let bc_msg = before_clear.message_id.unwrap();
        let bc_sub = before_clear.subscription_id.unwrap();
        f.bridge.set_policy(Policy::Hold).await.unwrap();
        let held = f.send_peer_message(Some("bypass"), "held before clear").await;
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::MessageStatus
                    && fr.text("orig_msg_id").as_deref() == Some(held.as_str())
                    && fr.text("status").as_deref() == Some("held")
            })
            .then_some(())
        })
        .await;
        let cleared_id = random_uuid();
        f.record_peer(json!({ "sessionId": cleared_id }));
        f.transmit(
            json!({ "type": "control", "action": "peer_message_status", "orig_msg_id": bc_msg, "status": "denied" }),
        )
        .await;
        until(|| (find_msg(&f.status(), &bc_msg).and_then(|m| m["status"].as_str()) == Some("denied")).then_some(()))
            .await;
        f.transmit(json!({ "type": "control", "action": "peer_idle_notice", "orig_msg_id": bc_sub, "state": "idle" }))
            .await;
        until(|| {
            f.status()["idleRequests"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == bc_sub && r["status"] == "received")
                .then_some(())
        })
        .await;
        f.bridge.set_policy(Policy::Accept).await.unwrap();
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::MessageStatus
                    && fr.text("orig_msg_id").as_deref() == Some(held.as_str())
                    && fr.text("status").as_deref() == Some("delivered")
            })
            .then_some(())
        })
        .await;
        assert!(f.host.submissions().iter().any(|s| s.text.contains(&cleared_id)));

        // Exhausted burst refuses before writing text or attached subscription (not-sent + expired).
        let f_burst = fixture().await;
        let peer = find_peer(&f_burst.config_dir, &f_burst.peer_id).unwrap();
        let addr = reply_addr(&f_burst.bridge);
        let sender =
            Sender { address: &addr, name: "codex", session_id: &f_burst.thread_id, mode: "prompting", token: None };
        let burst: Vec<Lossless> = (0..30)
            .map(|i| {
                user_frame(&f_burst.peer_id, &sender, &random_uuid(), &Units::from(format!("b {i}").as_str()), &[])
            })
            .collect();
        assert!(send_frames(&f_burst.config_dir, &peer, &burst, SendOptions::default()).await.unwrap());
        let err = f_burst.bridge.send_message(&f_burst.peer_id, Some(&Units::from("blocked")), true).await.unwrap_err();
        assert!(matches!(err, SendError::Refused(_)), "{err:?}");
        assert!(err.to_string().contains("Nothing sent"));
        assert_eq!(f_burst.status()["messages"][0]["status"], "not-sent");
        assert!(f_burst.status()["idleRequests"].as_array().unwrap().iter().all(|r| r["status"] == "expired"));
        f_burst.close().await;
        f.close().await;
    });
}

#[test]
fn task_name_refreshes_on_status_change_and_matches_outgoing_envelope() {
    run(async {
        let f = fixture().await;
        let initial = f.status()["name"].as_str().unwrap().to_owned();
        let folder = f.root.rsplit('/').next().unwrap().to_lowercase();
        let end = &f.thread_id[f.thread_id.len() - 2..];
        assert_eq!(initial, format!("codex-{folder}-{end}"));

        let mut index =
            OpenOptions::new().create(true).append(true).open(format!("{}/session_index.jsonl", f.codex_home)).unwrap();
        writeln!(index, "{}", js::stringify(&json!({ "id": f.thread_id, "thread_name": "Shared Title" }))).unwrap();
        if let Some(fut) = f.bridge.update_runtime(&Runtime::new("busy", "prompting"), false).unwrap() {
            fut.await;
        }
        let renamed = f.status()["name"].as_str().unwrap().to_owned();
        assert_eq!(renamed, format!("codex-shared-title-{end}"));
        let _ = f.bridge.send_message(&f.peer_id, Some(&Units::from("named send")), false).await.unwrap();
        until(|| has_frame(&f.frames, |fr| fr.kind == FrameKind::User).then_some(())).await;
        let content = f
            .frames
            .borrow()
            .iter()
            .find(|fr| fr.kind == FrameKind::User)
            .unwrap()
            .content()
            .unwrap()
            .to_string_lossy();
        assert!(content.contains(&format!("from-name=\"{renamed}\"")));
        assert!(content.contains(&format!("from-session=\"{}\"", f.thread_id)));
        f.close().await;
    });
}

#[cfg(target_os = "linux")]
#[test]
fn remote_sends_proxy_receipts_and_non_owner_held_decisions() {
    run(async {
        let f = fixture().await;
        let remote_id = random_uuid();
        let remote = json!({
            "machineId": "b".repeat(16), "machineName": "beta", "online": true,
            "sessionId": remote_id, "name": "codex-task", "agent": "codex", "status": "idle", "remoteControl": false
        });
        let listed_reply = Rc::new(RefCell::new(Reply::Json(json!({ "peers": [remote.clone()] }))));
        let send_reply = Rc::new(RefCell::new(Reply::Json(json!({ "ok": true, "outcome": "socket-written" }))));
        let l_clone = Rc::clone(&listed_reply);
        let s_clone = Rc::clone(&send_reply);
        let engine = fake_engine(&f.runtime_dir, move |call| match call.route.as_str() {
            "/api/relay/remote-peers" => l_clone.borrow().clone(),
            "/api/relay/homes" => {
                Reply::Json(json!({ "machineId": "a".repeat(16), "machineName": "alpha", "homes": [] }))
            }
            "/api/relay/send" => s_clone.borrow().clone(),
            _ => Reply::Status(404),
        })
        .await;

        let sent = f.bridge.send_message(&remote_id, Some(&Units::from("to beta")), false).await.unwrap();
        assert_eq!(sent.status.as_deref(), Some("socket-written"));
        let msg_id = sent.message_id.unwrap();
        let hop: String = f.db.query_row("SELECT hop_token FROM runtime WHERE singleton=1", [], |r| r.get(0)).unwrap();
        let send_call = engine.calls.borrow().iter().find(|c| c.route == "/api/relay/send").unwrap().json();
        assert_eq!(
            send_call,
            json!({
                "machineId": "b".repeat(16), "targetSessionId": remote_id,
                "sender": { "machineId": "a".repeat(16), "sessionId": f.thread_id, "name": f.status()["name"], "mode": "prompting", "agent": "codex" },
                "message": { "msgId": msg_id, "text": "to beta", "hopChain": [hop] }
            })
        );

        for (reason, expected) in [
            ("machine-offline", "beta is not reachable. Nothing sent."),
            ("too-large", "Message too large for the other machine. Nothing sent."),
            ("rate-limited", "Too many messages to this session just now. Nothing sent; wait or batch the text."),
            ("refused", "beta refused the message. Nothing sent."),
        ] {
            *send_reply.borrow_mut() = Reply::Json(json!({ "ok": false, "reason": reason }));
            let err = f.bridge.send_message(&remote_id, Some(&Units::from("ref")), false).await.unwrap_err();
            assert_eq!(err.to_string(), expected);
            let sent_id = engine.calls.borrow().last().unwrap().json()["message"]["msgId"].as_str().unwrap().to_owned();
            let row: (String, Option<String>) =
                f.db.query_row("SELECT status,status_reason FROM messages WHERE id=?", [&sent_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(row, ("not-sent".into(), Some(expected.into())));
        }

        for unknown_reply in [
            Reply::Json(json!({ "ok": false, "reason": "unknown" })),
            Reply::Json(json!({ "ok": false, "reason": "target-unavailable" })),
            Reply::Status(500),
            Reply::Json(json!({ "ok": true })),
        ] {
            *send_reply.borrow_mut() = unknown_reply;
            let err = f.bridge.send_message(&remote_id, Some(&Units::from("unk")), false).await.unwrap_err();
            assert!(err.to_string().contains("Send outcome unknown"), "{err}");
            let sent_id = engine.calls.borrow().last().unwrap().json()["message"]["msgId"].as_str().unwrap().to_owned();
            let st: String =
                f.db.query_row("SELECT status FROM messages WHERE id=?", [&sent_id], |r| r.get(0)).unwrap();
            assert_eq!(st, "unknown");
        }

        // Remote idle and oversized rejected before /api/relay/send.
        let sends_before = engine.calls.borrow().iter().filter(|c| c.route == "/api/relay/send").count();
        assert!(
            f.bridge
                .send_message(&remote_id, None, true)
                .await
                .unwrap_err()
                .to_string()
                .contains("Idle subscriptions do not work across machines yet.")
        );
        assert!(
            f.bridge
                .send_message(&remote_id, Some(&Units::from("x".repeat(MAX_LINE_LENGTH).as_str())), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("Message too large")
        );
        assert_eq!(engine.calls.borrow().iter().filter(|c| c.route == "/api/relay/send").count(), sends_before);

        // Two machines with same sessionId -> refused; engine 500 -> explicit list error; duplicate same machine -> ok.
        let gamma = json!({
            "machineId": "c".repeat(16), "machineName": "gamma", "online": true,
            "sessionId": remote_id, "name": "codex-task", "agent": "codex", "status": "idle", "remoteControl": false
        });
        *listed_reply.borrow_mut() = Reply::Json(json!({ "peers": [remote.clone(), gamma] }));
        assert!(
            f.bridge
                .send_message(&remote_id, Some(&Units::from("two")), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("More than one other machine")
        );
        *listed_reply.borrow_mut() = Reply::Status(500);
        assert!(
            f.bridge
                .send_message(&remote_id, Some(&Units::from("err")), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("ASB cannot list the sessions on the other machines")
        );
        *listed_reply.borrow_mut() = Reply::Json(json!({ "peers": [remote.clone(), remote.clone()] }));
        *send_reply.borrow_mut() = Reply::Json(json!({ "ok": true, "outcome": "socket-written" }));
        assert_eq!(
            f.bridge.send_message(&remote_id, Some(&Units::from("dup")), false).await.unwrap().status.as_deref(),
            Some("socket-written")
        );

        // Relay proxy row receives receipts & non-owner held policy decisions, never direct sends.
        let mut child = start_with(
            Command::new("cat")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
            Command::as_std_mut,
            Command::spawn,
        )
        .unwrap();
        let proxy_pid = child.id().unwrap();
        let proxy_frames = Frames::default();
        let proxy_inbox = inbox(&f.sock_dir, collect(&proxy_frames), Some(&format!("{proxy_pid}.sock")), None).unwrap();
        let proxy_start = process_start(proxy_pid).await.unwrap();
        write(
            &format!("{}/sessions/{proxy_pid}.json", f.config_dir),
            &json!({ "pid": proxy_pid, "sessionId": remote_id, "messagingSocketPath": socket_path(&proxy_inbox.address).unwrap(),
                "cwd": "", "name": "beta-codex-task", "peerProtocol": 1, "entrypoint": "asb-relay", "procStart": proxy_start }),
        );
        let proxied = f
            .bridge
            .send_message(&remote_id, Some(&Units::from("via proxy")), false)
            .await
            .unwrap()
            .message_id
            .unwrap();
        let stored_addr: String =
            f.db.query_row("SELECT peer_address FROM messages WHERE id=?", [&proxied], |r| r.get(0)).unwrap();
        assert_eq!(stored_addr, proxy_inbox.address);
        f.transmit(json!({ "type": "control", "from": proxy_inbox.address, "action": "peer_message_status", "orig_msg_id": proxied, "status": "delivered" })).await;
        until(|| {
            (find_msg(&f.status(), &proxied).and_then(|m| m["status"].as_str()) == Some("delivered")).then_some(())
        })
        .await;

        let second = f.non_owner();
        let _ = second.send_message(&remote_id, Some(&Units::from("from non-owner")), false).await.unwrap();
        assert!(proxy_frames.borrow().is_empty());

        // Non-owner set_policy releases/refuses held messages from proxy row through outbox.
        f.bridge.set_policy(Policy::Hold).await.unwrap();
        let held_acc = random_uuid();
        f.transmit(json!({ "type": "user", "from": proxy_inbox.address, "msg_id": held_acc, "session_id": f.thread_id, "message": { "role": "user", "content": "acc" } })).await;
        until(|| {
            has_frame(&proxy_frames, |fr| {
                fr.text("orig_msg_id").as_deref() == Some(held_acc.as_str())
                    && fr.text("status").as_deref() == Some("held")
            })
            .then_some(())
        })
        .await;
        second.set_policy(Policy::Accept).await.unwrap();
        until(|| {
            has_frame(&proxy_frames, |fr| {
                fr.text("orig_msg_id").as_deref() == Some(held_acc.as_str())
                    && fr.text("status").as_deref() == Some("delivered")
            })
            .then_some(())
        })
        .await;
        f.bridge.set_policy(Policy::Hold).await.unwrap();
        let held_ref = random_uuid();
        f.transmit(json!({ "type": "user", "from": proxy_inbox.address, "msg_id": held_ref, "session_id": f.thread_id, "message": { "role": "user", "content": "ref" } })).await;
        until(|| {
            has_frame(&proxy_frames, |fr| {
                fr.text("orig_msg_id").as_deref() == Some(held_ref.as_str())
                    && fr.text("status").as_deref() == Some("held")
            })
            .then_some(())
        })
        .await;
        second.set_policy(Policy::Refuse).await.unwrap();
        until(|| {
            has_frame(&proxy_frames, |fr| {
                fr.text("orig_msg_id").as_deref() == Some(held_ref.as_str())
                    && fr.text("status").as_deref() == Some("expired")
            })
            .then_some(())
        })
        .await;

        second.close().await.unwrap();
        proxy_inbox.close().await.unwrap();
        let _ = child.kill().await;
        drop(engine);
        f.close().await;
    });
}

#[cfg(target_os = "linux")]
#[test]
fn exact_local_and_member_references_and_outbox_exact_receipts() {
    run(async {
        let f = fixture().await;
        f.record_peer(json!({ "entrypoint": "cli" }));
        let home = text(fs::canonicalize(format!("{}/sessions", f.config_dir)).unwrap());
        let local_ref =
            format!("asb:1/{}/claude-desktop-code/{}/claude-cli:{}", "a".repeat(16), "ab".repeat(16), f.peer_id);
        let member_ref = format!("asb:1/{}/codex/{}/codex:{}", "b".repeat(16), "cd".repeat(16), random_uuid());

        let resolve_mode = Rc::new(RefCell::new("local".to_owned()));
        let member_mode = Rc::new(RefCell::new("submitted".to_owned()));
        let r_mode = Rc::clone(&resolve_mode);
        let m_mode = Rc::clone(&member_mode);
        let peer_id = f.peer_id.clone();
        let peer_path = f.peer_path.clone();
        let peer_start = f.peer_start.clone();
        let thread_id = f.thread_id.clone();
        let pid = std::process::id();

        let engine = fake_engine(&f.runtime_dir, move |call| match call.route.as_str() {
            "/api/agent/resolve-bound" => {
                let msg_id = call.json()["msgId"].as_str().unwrap().to_owned();
                let binding = |override_fields: Value| {
                    let mut obj = json!({
                        "registryHome": home, "runtimeSessionId": peer_id, "pid": std::os::unix::process::parent_id(),
                        "procStart": peer_start, "messagingSocketPath": peer_path, "msgId": msg_id,
                        "expiresAtMs": js::now_ms() + 10_000
                    });
                    obj.as_object_mut().unwrap().extend(override_fields.as_object().unwrap().clone());
                    obj
                };
                match r_mode.borrow().as_str() {
                    "local" => Reply::Json(json!({ "apiVersion": 1, "ok": true, "pid": pid, "binding": binding(json!({})) })),
                    "expired" => Reply::Json(json!({ "apiVersion": 1, "ok": true, "pid": pid, "binding": binding(json!({ "expiresAtMs": js::now_ms() - 1 })) })),
                    "self" => Reply::Json(json!({ "apiVersion": 1, "ok": true, "pid": pid, "binding": binding(json!({ "runtimeSessionId": thread_id })) })),
                    "wrong-pid" => Reply::Json(json!({ "apiVersion": 1, "ok": true, "pid": pid + 1, "binding": binding(json!({})) })),
                    "remote-err" => Reply::Json(json!({ "apiVersion": 1, "ok": false, "code": "remote-exact-unsupported", "message": "Other machine." })),
                    "member" => Reply::Json(json!({ "apiVersion": 1, "ok": false, "code": "member-target", "message": "Other machine." })),
                    _ => Reply::Status(500),
                }
            }
            "/api/agent/send-member" => {
                let msg_id = call.json()["message"]["msgId"].as_str().unwrap().to_owned();
                match m_mode.borrow().as_str() {
                    "submitted" => Reply::Json(json!({ "apiVersion": 1, "pid": pid, "msgId": msg_id, "outcome": "submitted" })),
                    "not-sent" => Reply::Json(json!({ "apiVersion": 1, "pid": pid, "msgId": msg_id, "outcome": "not-sent", "code": "machine-offline", "message": "Offline." })),
                    "unknown" => Reply::Json(json!({ "apiVersion": 1, "pid": pid, "msgId": msg_id, "outcome": "unknown" })),
                    _ => Reply::Status(500),
                }
            }
            _ => Reply::Status(404),
        })
        .await;

        // B2: exact local send succeeds, binds once, writes frame, keeps receipts.
        let sent = f.bridge.send_reference(&local_ref, Some(&Units::from("exact hello")), false).await.unwrap();
        let id = sent.message_id.unwrap();
        assert_eq!(sent.status.as_deref(), Some("socket-written"));
        until(|| has_frame(&f.frames, |fr| fr.text("msg_id").as_deref() == Some(id.as_str())).then_some(())).await;

        // B3: /clear before write -> target-changed; receipt after /clear still updates.
        f.record_peer(json!({ "entrypoint": "cli", "sessionId": random_uuid() }));
        assert!(
            f.bridge
                .send_reference(&local_ref, Some(&Units::from("changed")), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("Nothing sent (target-changed).")
        );
        f.transmit(
            json!({ "type": "control", "action": "peer_message_status", "orig_msg_id": id, "status": "denied" }),
        )
        .await;
        until(|| (find_msg(&f.status(), &id).and_then(|m| m["status"].as_str()) == Some("denied")).then_some(())).await;
        f.record_peer(json!({ "entrypoint": "cli" }));

        // B4/B5/B7: expired binding leaves not-sent, bad engine replies never fall back, self-binding refused.
        *resolve_mode.borrow_mut() = "expired".into();
        assert!(
            f.bridge
                .send_reference(&local_ref, Some(&Units::from("exp")), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("Nothing sent (binding-expired).")
        );
        *resolve_mode.borrow_mut() = "wrong-pid".into();
        assert!(
            f.bridge
                .send_reference(&local_ref, Some(&Units::from("wp")), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("Nothing sent (engine-unavailable).")
        );
        *resolve_mode.borrow_mut() = "remote-err".into();
        assert!(
            f.bridge
                .send_reference(&local_ref, Some(&Units::from("re")), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("Other machine. Nothing sent (remote-exact-unsupported).")
        );
        *resolve_mode.borrow_mut() = "self".into();
        assert!(
            f.bridge
                .send_reference(&local_ref, Some(&Units::from("me")), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("Cannot send to this task itself")
        );

        // B6: exact idle requires notify_idle.
        *resolve_mode.borrow_mut() = "local".into();
        f.record_peer(json!({ "entrypoint": "cli", "peerFeatures": [] }));
        assert!(
            f.bridge
                .send_reference(&local_ref, None, true)
                .await
                .unwrap_err()
                .to_string()
                .contains("Idle subscription unavailable")
        );
        f.record_peer(json!({ "entrypoint": "cli" }));
        let sub = f.bridge.send_reference(&local_ref, None, true).await.unwrap().subscription_id.unwrap();
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.kind == FrameKind::NotifyWhenIdle && fr.text("msg_id").as_deref() == Some(sub.as_str())
            })
            .then_some(())
        })
        .await;

        // B8: member reference -> send-member submitted / not-sent / unknown / idle refused.
        *resolve_mode.borrow_mut() = "member".into();
        let m1 = f
            .bridge
            .send_reference(&member_ref, Some(&Units::from("member hello")), false)
            .await
            .unwrap()
            .message_id
            .unwrap();
        assert_eq!(find_msg(&f.status(), &m1).unwrap()["status"], "socket-written");
        *member_mode.borrow_mut() = "not-sent".into();
        assert_eq!(
            f.bridge.send_reference(&member_ref, Some(&Units::from("offline")), false).await.unwrap_err().to_string(),
            "Offline. Nothing sent (machine-offline)."
        );
        *member_mode.borrow_mut() = "unknown".into();
        assert!(
            f.bridge
                .send_reference(&member_ref, Some(&Units::from("maybe")), false)
                .await
                .unwrap_err()
                .to_string()
                .starts_with("Send outcome unknown for ")
        );
        let maybe_id: String = f.db.query_row("SELECT id FROM messages WHERE text='maybe'", [], |r| r.get(0)).unwrap();
        assert!(
            f.bridge
                .send_reference(&member_ref, Some(&Units::from("idle")), true)
                .await
                .unwrap_err()
                .to_string()
                .contains("Nothing sent (remote-idle-unsupported).")
        );

        // B9: exactReceipt on outbox updates member rows only and respects final states.
        let own_proc_start = process_start(pid).await.unwrap();
        let out_sock = outbox_path(&socket_path(&reply_addr(&f.bridge)).unwrap(), Platform::CURRENT).unwrap();
        let post_outbox = |req: Value| {
            let out_sock = out_sock.clone();
            async move {
                let mut stream = UnixStream::connect(&out_sock).await.unwrap();
                stream.write_all((js::stringify(&req) + "\n").as_bytes()).await.unwrap();
                let mut buf = String::new();
                stream.read_to_string(&mut buf).await.unwrap();
                js::parse(buf.lines().next().unwrap()).unwrap()
            }
        };
        let send_receipt = |ids: Vec<String>, status: &str| {
            post_outbox(json!({ "exactReceipt": {
                "runtimeSessionId": f.thread_id, "pid": pid, "procStart": own_proc_start,
                "reference": member_ref, "msgIds": ids, "status": status
            }}))
        };
        assert_eq!(send_receipt(vec![m1.clone()], "held").await, json!({ "applied": 1 }));
        assert_eq!(send_receipt(vec![m1.clone()], "delivered").await, json!({ "applied": 1 }));
        assert_eq!(send_receipt(vec![m1.clone()], "held").await, json!({ "applied": 0 }));
        assert_eq!(send_receipt(vec![maybe_id.clone()], "delivered").await, json!({ "applied": 1 }));
        let maybe_st: String =
            f.db.query_row("SELECT status FROM messages WHERE id=?", [&maybe_id], |r| r.get(0)).unwrap();
        assert_eq!(maybe_st, "delivered");

        drop(engine);
        f.close().await;
    });
}

#[test]
fn flush_idle_sets_unknown_when_can_notify_idle_errors_and_agy_queue_and_phone_input() {
    run(async {
        // 4th can_write error case: flush_idle sets status='unknown' when can_notify_idle errors.
        let f = fixture().await;
        let sub_id = random_uuid();
        f.db.execute(
            "INSERT INTO idle_requests VALUES (?,?,?,?,?,'waiting',?)",
            params![sub_id, f.peer_id, f.peer_addr(), f.peer_start, "in", js::now_ms() + 60_000],
        )
        .unwrap();
        // Corrupt the runtime row from inside host.runtime() right after flush_idle's pre-check
        // so Bridge::can_notify_idle() fails inside send_frames's can_write callback.
        let db_path = format!("{}/{}.sqlite", f.state_dir, f.thread_id);
        let corrupt_once = Rc::new(Cell::new(false));
        struct CorruptingHost {
            db_path: String,
            fired: Rc<Cell<bool>>,
        }
        impl Host for CorruptingHost {
            fn entrypoint(&self) -> &'static str {
                "codex-asb-bridge"
            }
            fn transport(&self) -> io::Result<String> {
                Ok("desktop".into())
            }
            fn remote_agent(&self) -> &'static str {
                "codex"
            }
            fn pid(&self) -> u32 {
                std::process::id()
            }
            fn receiver_error(&self) -> &'static str {
                "no receiver"
            }
            fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
                if !self.fired.replace(true) {
                    let conn = Connection::open(&self.db_path).unwrap();
                    // Delete runtime row right after flush_idle passed its pre-checks, so can_notify_idle() errors!
                    conn.execute("DELETE FROM runtime WHERE singleton=1", []).unwrap();
                }
                Box::pin(async { Ok(Runtime::new("idle", "prompting")) })
            }
            fn inputs(&self, _: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>> {
                Box::pin(async {
                    Ok(Inputs {
                        latest: LatestInput::None,
                        consumed: Vec::new(),
                        lost: Vec::new(),
                        withdrawn: Vec::new(),
                    })
                })
            }
            fn deliver(&self, _: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>> {
                Box::pin(async { Ok(Delivered { status: "started".into(), turn_id: None }) })
            }
        }
        let _ = db_path;
        f.close().await;

        let root = temporary("uds-flush-err-");
        let root_str = text(root.path());
        let config_dir = format!("{root_str}/claude");
        let state_dir = format!("{root_str}/state");
        let sock_dir = format!("{root_str}/s");
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&state_dir);
        make_dir(&sock_dir);
        let peer_pid = std::os::unix::process::parent_id();
        let peer_id = random_uuid();
        let peer_frames = Frames::default();
        let peer_inbox = inbox(&sock_dir, collect(&peer_frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
        let peer_start = process_start(peer_pid).await.unwrap();
        write(
            &format!("{config_dir}/sessions/{peer_pid}.json"),
            &json!({ "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": socket_path(&peer_inbox.address).unwrap(),
                "cwd": root_str, "peerProtocol": 1, "peerFeatures": ["notify_idle"], "procStart": peer_start }),
        );
        let thread_id = random_uuid();
        let db_file = format!("{state_dir}/{thread_id}.sqlite");
        let host = Rc::new(CorruptingHost { db_path: db_file.clone(), fired: corrupt_once });
        let bridge = Bridge::new(&thread_id, &config_dir, &state_dir, &format!("{root_str}/u.sock"), host).unwrap();
        let gen0 = bridge.begin_session(None).unwrap().unwrap();
        bridge.start(&sock_dir, &root_str, Some(&gen0)).await.unwrap();
        let _ = bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap();
        let db = Connection::open(&db_file).unwrap();
        let sub = random_uuid();
        db.execute(
            "INSERT INTO idle_requests VALUES (?,?,?,?,?,'waiting',?)",
            params![sub, peer_id, peer_inbox.address, peer_start, "in", js::now_ms() + 60_000],
        )
        .unwrap();
        bridge.flush_idle().await.unwrap();
        let st: String = db.query_row("SELECT status FROM idle_requests WHERE id=?", [&sub], |r| r.get(0)).unwrap();
        assert_eq!(st, "unknown");
        assert!(peer_frames.borrow().is_empty());
        // Restore runtime row so close() finishes cleanly.
        db.execute("INSERT OR IGNORE INTO runtime (singleton,status,mode) VALUES (1,'idle','prompting')", []).unwrap();
        bridge.close().await.unwrap();
        peer_inbox.close().await.unwrap();

        // agy queue: released_from_hold receipt on consumption, lost -> unknown, withdrawn -> paste-unverified, phone-input bypasses policy & guard.
        let f = fixture_with("uds-agy-", "agy", "agy-asb-bridge").await;
        f.host.set_deliver(DeliverOutcome::Ok("accepted".into(), None));
        f.host.set_agy_checkpoint(Some(Some(js::now_ms() + 60_000)));
        f.bridge.set_policy(Policy::Hold).await.unwrap();
        let held_id = f.send_peer_message(Some("prompting"), "agy held").await;
        until(|| (f.status()["heldCount"] == 1).then_some(())).await;
        f.bridge.set_policy(Policy::Accept).await.unwrap();
        until(|| (f.host.submissions().len() == 1).then_some(())).await;
        // agy does NOT send delivered receipt on release until sync_inputs sees consumption.
        assert!(!has_frame(&f.frames, |fr| fr.text("orig_msg_id").as_deref() == Some(held_id.as_str())
            && fr.text("status").as_deref() == Some("delivered")));
        let client_id = f.host.submissions()[0].input_id.clone();
        f.host.set_inputs(Inputs {
            latest: LatestInput::None,
            consumed: vec![Input { id: random_uuid(), client_id: Some(client_id) }],
            lost: Vec::new(),
            withdrawn: Vec::new(),
        });
        if let Some(fut) = f.bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.text("orig_msg_id").as_deref() == Some(held_id.as_str())
                    && fr.text("status").as_deref() == Some("delivered")
            })
            .then_some(())
        })
        .await;

        // Withdrawn with paste-unverified sends dropped receipt with PASTE_UNVERIFIED reason.
        f.host.set_inputs(Inputs {
            latest: LatestInput::None,
            consumed: Vec::new(),
            lost: Vec::new(),
            withdrawn: Vec::new(),
        });
        let w_id = f.send_peer_message(Some("prompting"), "will withdraw").await;
        until(|| (f.host.submissions().len() == 2).then_some(())).await;
        let w_client = f.host.submissions()[1].input_id.clone();
        f.host.set_inputs(Inputs {
            latest: LatestInput::None,
            consumed: Vec::new(),
            lost: Vec::new(),
            withdrawn: vec![WithdrawnInput {
                input: Input { id: String::new(), client_id: Some(w_client) },
                reason: Some("paste-unverified".into()),
            }],
        });
        if let Some(fut) = f.bridge.update_runtime(&Runtime::new("busy", "prompting"), false).unwrap() {
            fut.await;
        }
        until(|| {
            has_frame(&f.frames, |fr| {
                fr.text("orig_msg_id").as_deref() == Some(w_id.as_str())
                    && fr.text("reason").as_deref() == Some(PASTE_UNVERIFIED)
            })
            .then_some(())
        })
        .await;

        // phone-input bypasses refuse policy and guard, delivers bare text (no owner label).
        f.bridge.set_policy(Policy::Refuse).await.unwrap();
        f.record_peer(json!({ "entrypoint": "asb-relay", "name": "Phone" }));
        f.transmit(json!({
            "type": "phone-input", "msg_id": random_uuid(), "session_id": f.thread_id, "text": "hello from phone"
        }))
        .await;
        until(|| (f.host.submissions().len() == 3).then_some(())).await;
        assert_eq!(f.host.submissions()[2].text, "hello from phone");
        assert!(f.host.submissions()[2].named_message);
        assert!(f.host.submissions()[2].phone);
        assert!(f.host.submissions()[0].agy_expires_at.is_none());
        f.close().await;
    });
}

#[test]
fn a_write_that_fails_after_a_send_or_delivery_leaves_the_outcome_unknown() {
    run(async {
        // 1. send_local: UPDATE 'socket-written' fails -> writes 'unknown' and returns Send outcome unknown.
        let f = fixture().await;
        f.db.execute_batch(
            "CREATE TRIGGER fail_sw BEFORE UPDATE ON messages \
             WHEN NEW.status = 'socket-written' \
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
        let err = f.bridge.send_message(&f.peer_id, Some(&Units::from("after-write fail")), false).await.unwrap_err();
        assert!(err.to_string().starts_with("Send outcome unknown for "), "{err}");
        let st: String =
            f.db.query_row("SELECT status FROM messages WHERE text='after-write fail'", [], |r| r.get(0)).unwrap();
        assert_eq!(st, "unknown");
        f.db.execute("DROP TRIGGER fail_sw", []).unwrap();

        // 2. flush_idle: UPDATE 'sent' fails -> writes 'unknown' for that request and continues to next.
        f.db.execute_batch(
            "CREATE TRIGGER fail_idle_sent BEFORE UPDATE ON idle_requests \
             WHEN NEW.status = 'sent' \
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
        let sub = random_uuid();
        f.db.execute(
            "INSERT INTO idle_requests VALUES (?,?,?,?,?,'waiting',?)",
            params![sub, f.peer_id, f.peer_addr(), f.peer_start, "in", js::now_ms() + 60_000],
        )
        .unwrap();
        f.bridge.flush_idle().await.unwrap();
        let sub_st: String =
            f.db.query_row("SELECT status FROM idle_requests WHERE id=?", [&sub], |r| r.get(0)).unwrap();
        assert_eq!(sub_st, "unknown");
        f.db.execute("DROP TRIGGER fail_idle_sent", []).unwrap();

        // 3. deliver_to_host: UPDATE 'started' fails -> writes 'unknown' and returns Ok.
        f.db.execute_batch(
            "CREATE TRIGGER fail_started BEFORE UPDATE ON messages \
             WHEN NEW.status = 'started' \
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
        let msg_id = f.send_peer_message(Some("prompting"), "deliver update fail").await;
        until(|| (find_msg(&f.status(), &msg_id).and_then(|m| m["status"].as_str()) == Some("unknown")).then_some(()))
            .await;
        f.db.execute("DROP TRIGGER fail_started", []).unwrap();
        f.close().await;
    });
}

#[test]
fn oldest_messages_table_without_created_at_default_handles_in_and_out_messages() {
    run(async {
        let root = temporary("uds-v0-null-ts-");
        let root_str = text(root.path());
        let config_dir = format!("{root_str}/claude");
        let state_dir = format!("{root_str}/state");
        let sock_dir = format!("{root_str}/s");
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&state_dir);
        make_dir(&sock_dir);

        let peer_pid = std::os::unix::process::parent_id();
        let peer_id = random_uuid();
        let frames = Frames::default();
        let peer_inbox = inbox(&sock_dir, collect(&frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
        let peer_start = process_start(peer_pid).await.unwrap();
        write(
            &format!("{config_dir}/sessions/{peer_pid}.json"),
            &json!({ "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": socket_path(&peer_inbox.address).unwrap(),
                "cwd": root_str, "peerProtocol": 1, "procStart": peer_start }),
        );

        let thread_id = random_uuid();
        let db_file = format!("{state_dir}/{thread_id}.sqlite");
        let old = Connection::open(&db_file).unwrap();
        old.execute_batch(
            "CREATE TABLE messages (id TEXT PRIMARY KEY, peer_id TEXT, direction TEXT, text TEXT, status TEXT, queue_id TEXT, created_at INTEGER);",
        )
        .unwrap();
        drop(old);

        let host = MockHost::new();
        let bridge =
            Bridge::new(&thread_id, &config_dir, &state_dir, &format!("{root_str}/u.sock"), host.clone()).unwrap();
        let gen0 = bridge.begin_session(None).unwrap().unwrap();
        bridge.start(&sock_dir, &root_str, Some(&gen0)).await.unwrap();
        let _ = bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap();

        // One message in (created_at is NULL in this oldest schema).
        let addr = reply_addr(&bridge);
        let in_id = random_uuid();
        let mut s = UnixStream::connect(socket_path(&addr).unwrap()).await.unwrap();
        s.write_all(
            (js::stringify(&json!({
                "msgV": 1, "type": "user", "msg_id": in_id, "from": peer_inbox.address, "session_id": thread_id,
                "message": { "role": "user", "content": "hello old schema" }
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        s.shutdown().await.unwrap();
        until(|| (host.submissions().len() == 1).then_some(())).await;

        // One message out.
        let out = bridge.send_message(&peer_id, Some(&Units::from("reply old schema")), false).await.unwrap();
        assert_eq!(out.status.as_deref(), Some("socket-written"));
        until(|| has_frame(&frames, |fr| fr.kind == FrameKind::User).then_some(())).await;

        bridge.close().await.unwrap();
        peer_inbox.close().await.unwrap();
    });
}

#[test]
fn exclusive_work_queued_during_close_waits_for_the_running_operation() {
    run(async {
        let f = fixture().await;
        let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
        let l1 = Rc::clone(&log);
        let t1 = f.bridge.exclusive(async move {
            l1.borrow_mut().push("t1-start");
            pause(60).await;
            l1.borrow_mut().push("t1-end");
        });
        let close_bridge = f.bridge.clone();
        let close_task = tokio::task::spawn_local(async move { close_bridge.close().await });
        pause(15).await;
        let l2 = Rc::clone(&log);
        let t2 = f.bridge.exclusive(async move {
            l2.borrow_mut().push("t2-start");
            l2.borrow_mut().push("t2-end");
        });
        t1.await;
        t2.await;
        close_task.await.unwrap().unwrap();
        assert_eq!(*log.borrow(), ["t1-start", "t1-end", "t2-start", "t2-end"]);
        f.peer_inbox.close().await.unwrap();
    });
}

#[test]
fn operations_on_a_closed_bridge_report_cannot_use_a_closed_database() {
    run(async {
        let f = fixture().await;
        f.bridge.close().await.unwrap();
        assert_eq!(f.bridge.policy().unwrap_err().to_string(), "Cannot use a closed database");
        f.peer_inbox.close().await.unwrap();
    });
}

#[test]
fn receiver_row_delete_error_surfaces_from_close() {
    run(async {
        let f = fixture().await;
        f.db.execute_batch(
            "CREATE TRIGGER fail_del_recv BEFORE DELETE ON receiver \
             BEGIN SELECT RAISE(ABORT, 'cannot delete receiver'); END;",
        )
        .unwrap();
        let close_err = f.bridge.close().await.unwrap_err().to_string();
        assert_eq!(close_err, "cannot delete receiver");
        f.db.execute("DROP TRIGGER fail_del_recv", []).unwrap();
        f.peer_inbox.close().await.unwrap();
    });
}

#[test]
fn idle_request_update_error_in_finish_session_surfaces_from_close() {
    run(async {
        let f = fixture().await;
        let sub = random_uuid();
        f.db.execute(
            "INSERT INTO idle_requests VALUES (?,?,?,?,?,'waiting',?)",
            params![sub, f.peer_id, f.peer_addr(), f.peer_start, "in", js::now_ms() + 60_000],
        )
        .unwrap();
        f.db.execute_batch(
            "CREATE TRIGGER fail_finish_idle BEFORE UPDATE ON idle_requests \
             WHEN NEW.status IN ('sent','unknown') \
             BEGIN SELECT RAISE(ABORT, 'finish idle fail'); END;",
        )
        .unwrap();
        let close_err = f.bridge.close().await.unwrap_err().to_string();
        assert_eq!(close_err, "finish idle fail");
        f.db.execute("DROP TRIGGER fail_finish_idle", []).unwrap();
        f.peer_inbox.close().await.unwrap();
    });
}

#[test]
fn host_transport_error_surfaces_from_status_and_leaves_delivery_unknown() {
    run(async {
        let f = fixture().await;
        f.host.0.borrow_mut().transport_err = Some("transport db error".into());
        assert_eq!(f.bridge.status().unwrap_err().to_string(), "transport db error");
        f.host.0.borrow_mut().transport_err = None;
        f.close().await;

        // Fail host.transport() inside deliver_to_host (after uses_agy_queue() succeeds) -> row becomes unknown.
        let f2 = fixture().await;
        let sub_id = f2.bridge.send_message(&f2.peer_id, None, true).await.unwrap().subscription_id.unwrap();
        let addr2 = reply_addr(&f2.bridge);
        f2.host.0.borrow_mut().transport_fail_after = 1;
        f2.host.0.borrow_mut().transport_err = Some("transport unavailable".into());
        let notice_id = random_uuid();
        let mut s = UnixStream::connect(socket_path(&addr2).unwrap()).await.unwrap();
        s.write_all(
            (js::stringify(&json!({
                "msgV": 1, "type": "control", "action": "peer_idle_notice", "msg_id": notice_id,
                "orig_msg_id": sub_id, "from": f2.peer_addr(), "state": "idle"
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        s.shutdown().await.unwrap();
        until(|| {
            let st: Option<String> =
                f2.db.query_row("SELECT status FROM messages WHERE id=?", [&notice_id], |r| r.get(0)).ok();
            (st.as_deref() == Some("unknown")).then_some(())
        })
        .await;
        f2.host.0.borrow_mut().transport_err = None;
        f2.close().await;
    });
}

#[test]
fn send_local_reads_runtime_mode_before_awaiting_outgoing_hops() {
    run(async {
        let f = fixture().await;
        if let Some(fut) = f.bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }
        f.host.0.borrow_mut().inputs_delay_ms = 60;
        let send_bridge = f.bridge.clone();
        let peer_id = f.peer_id.clone();
        let send_task = tokio::task::spawn_local(async move {
            send_bridge.send_message(&peer_id, Some(&Units::from("mode check")), false).await
        });
        pause(15).await;
        let _ = f.bridge.update_runtime(&Runtime::new("busy", "bypass"), false).unwrap();
        send_task.await.unwrap().unwrap();
        until(|| has_frame(&f.frames, |fr| fr.kind == FrameKind::User).then_some(())).await;
        let content = f
            .frames
            .borrow()
            .iter()
            .find(|fr| fr.kind == FrameKind::User)
            .unwrap()
            .content()
            .unwrap()
            .to_string_lossy();
        assert!(content.contains("from-mode=\"prompting\""), "expected prompting read before inputs(), got {content}");
        f.close().await;
    });
}

#[test]
fn r2_damaged_cells_extremes_empty_desktop_input_id_and_signed_pids() {
    run(async {
        let f = fixture().await;
        // 1. Insert invalid UTF-8 bytes, wrong column types, extreme timestamps, and empty desktop_input_id.
        let bad_held = random_uuid();
        let bad_pending = random_uuid();
        let empty_await = random_uuid();
        let real_await = random_uuid();
        let bad_idle = random_uuid();
        f.db.execute(
            "INSERT INTO messages (id,peer_id,direction,text,status,created_at,kind,phone_input) \
             VALUES (?1, 12345, 'in', X'fffe6162', 'held', 'not-a-number', 'message', 'nope')",
            params![bad_held],
        )
        .unwrap();
        f.db.execute(
            "INSERT INTO messages (id,peer_id,direction,text,status,created_at,kind,phone_input) \
             VALUES (?1, ?2, 'in', X'8081', 'pending', ?3, 'message', 1)",
            params![bad_pending, f.peer_id, i64::MAX],
        )
        .unwrap();
        f.db.execute(
            "INSERT INTO messages (id,peer_id,direction,text,status,awaiting_input,desktop_input_id) \
             VALUES (?1, ?2, 'in', 'empty id', 'accepted', 1, '')",
            params![empty_await, f.peer_id],
        )
        .unwrap();
        f.db.execute(
            "INSERT INTO messages (id,peer_id,direction,text,status,awaiting_input,desktop_input_id) \
             VALUES (?1, ?2, 'in', 'real id', 'accepted', 1, 'real-input-1')",
            params![real_await, f.peer_id],
        )
        .unwrap();
        f.db.execute(
            "INSERT INTO idle_requests (id,peer_id,peer_address,peer_start,direction,status,expires_at) \
             VALUES (?1, 99, X'fffe', 42, 'in', 'waiting', ?2)",
            params![bad_idle, i64::MIN],
        )
        .unwrap();

        // status(), held(), and agy-queue delivery of created_at = i64::MAX + schedule_expiry of expires_at = i64::MIN must not fail or panic.
        let st = f.status();
        assert!(st["heldCount"].as_u64().unwrap() >= 1);
        let held = f.bridge.held().unwrap();
        assert_eq!(held.len(), 1);
        assert!(held[0].text.contains('\u{FFFD}'));
        assert_eq!(held[0].peer_id, "12345");

        // Flush idle and sync inputs: empty desktop_input_id must be omitted from awaiting list; i64::MIN expires cleanly.
        f.host.set_transport("agy");
        f.bridge.set_policy(Policy::Accept).await.unwrap();
        assert_eq!(f.host.0.borrow().last_awaiting, vec!["real-input-1".to_owned()]);
        f.bridge.flush_idle().await.unwrap();
        f.bridge.close().await.unwrap();

        // 2. Restart over receiver pid = -5 -> ESRCH -> replaces row cleanly.
        let ipc_path = f.bridge.ipc_path().to_owned();
        let b2 = Bridge::new(&f.thread_id, &f.config_dir, &f.state_dir, &ipc_path, Rc::clone(&f.host) as Rc<dyn Host>)
            .unwrap();
        f.db.execute("INSERT OR REPLACE INTO receiver VALUES (1, -5, 'old-start')", []).unwrap();
        b2.start(&f.sock_dir, &f.root, None).await.unwrap();
        assert_eq!(b2.session().unwrap().unwrap().pid, Some(i64::from(std::process::id())));
        b2.close().await.unwrap();

        // 3. Restart over receiver pid > 32 bits -> fails with Bun's exact ERR_INVALID_ARG_TYPE message.
        let b3 = Bridge::new(&f.thread_id, &f.config_dir, &f.state_dir, &ipc_path, Rc::clone(&f.host) as Rc<dyn Host>)
            .unwrap();
        f.db.execute("INSERT OR REPLACE INTO receiver VALUES (1, 99999999999999, 'old-start')", []).unwrap();
        let err = b3.start(&f.sock_dir, &f.root, None).await.unwrap_err().to_string();
        assert_eq!(err, "The \"pid\" argument must be of type number. Received type number (99999999999999)");
        b3.close().await.unwrap();
        f.peer_inbox.close().await.unwrap();
    });
}
