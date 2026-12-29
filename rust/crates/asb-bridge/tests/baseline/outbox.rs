//! The names, the inbox, and the outbox of `bridge/test/protocol.test.ts`, as far as they need no Bridge.

use std::cell::{Cell, RefCell};
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::rc::Rc;

use asb_bridge::outbound::{
    Binding, ExactReceipt, OutboundHandlers, OutboundServer, bound_peer, outbound_server, refresh_receiver,
    request_receiver, send_bound, send_bound_via_receiver, send_via_receiver,
};
use asb_bridge::peer::{
    Frame, Inbox, Peer, Registration, SendError, SendOptions, Sender, account_receipt, find_peer, inbox, peer_address,
    peers, register, remove_receiver_files, remove_stale_receivers, send_frames, socket_path, user_frame,
};
use asb_bridge::platform::{outbox_path, process_start};
use asb_core::js::{self, Lossless};
use asb_core::platform::Platform;
use asb_core::process::random_uuid;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::net::UnixStream;

use crate::support::{Frames, collect, contents, identity, make_dir, pause, run, temporary, text, until, write};

const FAILED: &str = "Local send failed; inspect status before retrying";

#[derive(Default)]
struct Handlers {
    is_closing: Cell<bool>,
    fail_can_write: Cell<bool>,
    requests: Cell<usize>,
    receipts: RefCell<Vec<ExactReceipt>>,
}

impl OutboundHandlers for Handlers {
    fn can_write(&self, _: &[Frame]) -> io::Result<bool> {
        if self.fail_can_write.get() {
            return Err(io::Error::other("database is locked"));
        }
        Ok(!self.is_closing.get())
    }

    fn on_request(&self) -> io::Result<()> {
        self.requests.set(self.requests.get() + 1);
        Ok(())
    }

    fn on_receipt(&self, receipt: &ExactReceipt) -> io::Result<usize> {
        self.receipts.borrow_mut().push(receipt.clone());
        Ok(receipt.msg_ids.len())
    }
}

/// A receiver of this process with its outbox, and a peer with the PID of the parent process whose inbox is also here.
struct Pair {
    _root: TempDir,
    root: String,
    config_dir: String,
    handlers: Rc<Handlers>,
    receiver: Peer,
    address: String,
    inbox: Inbox,
    registration: Registration,
    outbox: OutboundServer,
    peer_pid: u32,
    peer_id: String,
    peer_inbox: Inbox,
    peer_start: String,
    /// What the peer got.
    frames: Frames,
}

async fn pair() -> Pair {
    let folder = temporary("asb-outbox-");
    let root = text(folder.path());
    let (config_dir, directory) = (format!("{root}/claude"), format!("{root}/s"));
    make_dir(&format!("{config_dir}/sessions"));
    make_dir(&directory);
    let own_inbox = inbox(&directory, |_| Ok(()), None, None).unwrap();
    let address = own_inbox.address.clone();
    let id = random_uuid();
    let identity = identity(std::process::id(), "");
    let registration = register(&config_dir, &id, &address, &root, "idle", None, identity).await.unwrap();
    let handlers = Rc::new(Handlers::default());
    let path = outbox_path(&socket_path(&address).unwrap(), Platform::CURRENT).unwrap();
    let outbox = outbound_server(&path, &config_dir, &address, None, handlers.clone()).unwrap();
    let frames = Frames::default();
    let peer_pid = std::os::unix::process::parent_id();
    let peer_inbox = inbox(&directory, collect(&frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
    let pair = Pair {
        _root: folder,
        receiver: find_peer(&config_dir, &id).unwrap(),
        config_dir,
        root,
        handlers,
        address,
        inbox: own_inbox,
        registration,
        outbox,
        peer_pid,
        peer_id: random_uuid(),
        peer_inbox,
        peer_start: process_start(peer_pid).await.unwrap(),
        frames,
    };
    pair.record(json!({}));
    pair
}

fn merged(mut value: Value, change: &Value) -> Value {
    value.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
    value
}

impl Pair {
    fn peer_path(&self) -> String {
        socket_path(&self.peer_inbox.address).unwrap()
    }

    /// Writes the row of the peer with changes.
    fn record(&self, change: Value) {
        let row = json!({ "pid": self.peer_pid, "sessionId": self.peer_id, "messagingSocketPath": self.peer_path(), "cwd": self.root,
            "peerProtocol": 1, "peerFeatures": ["notify_idle"], "entrypoint": "cli", "procStart": self.peer_start });
        write(&format!("{}/sessions/{}.json", self.config_dir, self.peer_pid), &merged(row, &change));
    }

    fn peer(&self) -> Peer {
        peers(&self.config_dir).unwrap().into_iter().find(|peer| peer.pid == self.peer_pid).unwrap()
    }

    fn message(&self, content: &str) -> Value {
        json!({ "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": self.address, "session_id": self.peer_id,
            "message": { "role": "user", "content": content } })
    }

    fn binding(&self, msg_id: &str, change: Value) -> Value {
        let home = text(std::fs::canonicalize(format!("{}/sessions", self.config_dir)).unwrap());
        let binding = json!({ "registryHome": home, "runtimeSessionId": self.peer_id, "pid": self.peer_pid,
            "procStart": self.peer_start, "messagingSocketPath": self.peer_path(), "msgId": msg_id, "expiresAtMs": js::now_ms() + 10_000 });
        merged(binding, &change)
    }

    async fn ask(&self, request: Value) -> Value {
        let request = Lossless::from(request);
        request_receiver(&self.config_dir, &self.receiver.process(), &request, None, false).await.unwrap().to_value()
    }

    async fn close(&self) {
        self.outbox.close().await.unwrap();
        self.registration.close().unwrap();
        self.inbox.close().await.unwrap();
        self.peer_inbox.close().await.unwrap();
    }
}

#[test]
fn registered_task_names_follow_the_latest_codex_title_home_prefix_and_folder_fallback() {
    run(async {
        let root = temporary("uds-names-");
        let root = text(root.path());
        make_dir(&format!("{root}/s"));
        let own_inbox = inbox(&format!("{root}/s"), |_| Ok(()), Some("name.sock"), None).unwrap();
        let id = random_uuid();
        let end = &id[id.len() - 2..];
        let name = async |home: &str| {
            let identity = identity(std::process::id(), home);
            let registration = register(&root, &id, &own_inbox.address, &root, "idle", None, identity).await.unwrap();
            let name = find_peer(&root, &id).unwrap().name.to_string_lossy();
            registration.close().unwrap();
            name
        };
        let title = |home: &str, id: &str, name: &str| {
            let path = format!("{home}/session_index.jsonl");
            let mut file = OpenOptions::new().create(true).append(true).open(path).unwrap();
            writeln!(file, "{}", js::stringify(&json!({ "id": id, "thread_name": name }))).unwrap();
        };
        let base = root.rsplit('/').next().unwrap().to_lowercase();
        let folder = format!("codex-{base}-{end}");
        let home = format!("{root}/.codex");
        make_dir(&home);
        assert_eq!(name(&home).await, folder);
        std::fs::write(format!("{home}/session_index.jsonl"), "not json\n").unwrap();
        title(&home, &random_uuid(), "other task");
        for (entry, wanted) in [
            ("Investigate bridge implementations", "codex-investigate-bridge-imp"),
            ("bridge-investigation", "codex-bridge-investigation"),
            ("abcdefghijklmnopqrstu vwxyz", "codex-abcdefghijklmnopqrstu"),
        ] {
            title(&home, &id, entry);
            assert_eq!(name(&home).await, format!("{wanted}-{end}"));
        }
        title(&home, &id, "!!! ???");
        assert_eq!(name(&home).await, folder);
        for (home, prefix) in
            [(".codex-personal", "codex-personal"), ("Work", "codex-work"), ("codex", "codex"), ("!!!", "codex")]
        {
            let home = format!("{root}/{home}");
            make_dir(&home);
            title(&home, &id, "Shared Title");
            assert_eq!(name(&home).await, format!("{prefix}-shared-title-{end}"));
        }
        own_inbox.close().await.unwrap();
    });
}

/// The part of `the registered task name refreshes on status change, stays unique among live peers` with no Bridge.
#[cfg(target_os = "linux")]
#[test]
fn a_row_keeps_its_name_while_its_base_holds_and_a_rename_needs_no_new_status() {
    run(async {
        let f = pair().await;
        let row = || find_peer(&f.config_dir, &f.receiver.session_id).unwrap();
        let base = Rc::new(RefCell::new("pi-one".to_owned()));
        f.registration.close().unwrap();
        let mut own = identity(std::process::id(), "");
        let next = Rc::clone(&base);
        own.name_base = Some(Rc::new(move |_, _| next.borrow().clone()));
        own.entrypoint = Some("pi-asb-bridge".into());
        own.extra =
            [("opencodeSessionId".into(), Lossless::from(json!("ses_x"))), ("cwd".into(), json!("/other").into())]
                .into_iter()
                .collect();
        let id = &f.receiver.session_id;
        let registration = register(&f.config_dir, id, &f.address, &f.root, "idle", None, own).await.unwrap();
        let end = &id[id.len() - 2..];
        let raw = std::fs::read_to_string(format!("{}/sessions/{}.json", f.config_dir, std::process::id())).unwrap();
        let start = row().started_at.unwrap();
        let wanted = format!(
            r#"{{"pid":{},"sessionId":"{id}","cwd":"/other","name":"pi-one-{end}","startedAt":{start},"procStart":"{}","peerProtocol":1,"kind":"interactive","entrypoint":"pi-asb-bridge","messagingSocketPath":"{}","status":"idle","statusUpdatedAt":"#,
            std::process::id(),
            f.receiver.proc_start.as_ref().unwrap(),
            f.receiver.messaging_socket_path
        );
        assert!(raw.starts_with(&wanted), "{raw}\n{wanted}");
        assert!(
            raw.ends_with(r#","peerFeatures":["notify_idle","phone-input"],"opencodeSessionId":"ses_x"}"#),
            "{raw}"
        );
        f.record(json!({ "name": format!("pi-two-{end}") }));
        base.replace("pi-two".into());
        registration.update("idle", false).unwrap();
        assert_eq!(row().name, (&*format!("pi-one-{end}")).into());
        registration.update("idle", true).unwrap();
        // The peer has the short name already.
        assert_eq!(row().name, (&*format!("pi-two-{}", &id[id.len() - 4..])).into());
        base.replace("user".into());
        registration.update("busy", false).unwrap();
        assert_eq!((row().name, row().status), ((&*format!("peer-user-{end}")).into(), "busy".into()));
        // The status that is in the memory after a failed write is not written again, as in the baseline.
        let sessions = format!("{}/sessions", f.config_dir);
        asb_core::safe_file::set_mode(&sessions, 0o500).unwrap();
        assert!(
            registration
                .update("idle", false)
                .unwrap_err()
                .to_string()
                .starts_with("EACCES: permission denied, open '")
        );
        asb_core::safe_file::set_mode(&sessions, 0o700).unwrap();
        registration.update("idle", false).unwrap();
        assert_eq!(row().status, "busy".into());
        write(
            &format!("{sessions}/{}.json", std::process::id()),
            &json!({ "sessionId": random_uuid(), "procStart": "1" }),
        );
        assert_eq!(registration.update("busy", false).unwrap_err().to_string(), "Receiver registration changed");
        assert_eq!(registration.close().unwrap_err().to_string(), "Receiver registration changed");
    });
}

/// `removeStaleReceivers` and `removeReceiverFiles`: the baseline tests them only through a Bridge.
#[test]
fn only_a_start_time_that_was_read_and_differs_removes_the_row_of_a_dead_receiver() {
    run(async {
        let f = pair().await;
        let count = || peers(&f.config_dir).unwrap().len();
        let clean = async || remove_stale_receivers(&f.config_dir, &f.peer_id, "codex-asb-bridge").await.unwrap();
        for change in [
            json!({ "entrypoint": "codex-asb-bridge" }),
            json!({ "entrypoint": "codex-asb-bridge", "procStart": "" }),
            json!({ "entrypoint": "cli", "procStart": "1" }),
            json!({ "entrypoint": "codex-asb-bridge", "procStart": "1", "sessionId": random_uuid() }),
        ] {
            f.record(change);
            clean().await;
            assert_eq!(count(), 2);
        }
        f.record(json!({ "entrypoint": "codex-asb-bridge", "procStart": "1" }));
        remove_receiver_files(&f.config_dir, f.peer_pid, "2");
        assert_eq!(count(), 2);
        clean().await;
        assert_eq!(count(), 1);
        f.close().await;
    });
}

#[test]
fn the_outbound_socket_sends_only_this_receiver_own_frames_to_the_peer_they_name() {
    run(async {
        let f = pair().await;
        let target = json!({ "sessionId": f.peer_id, "socketPath": f.peer_path(), "procStart": f.peer_start });
        let with = |change: Value, frame: Value| merged(merged(target.clone(), &json!({ "frames": [frame] })), &change);
        let good = f.message("outbound probe");
        assert_eq!(f.ask(with(json!({}), good.clone())).await, json!({ "written": true }));
        let mut other = good.clone();
        other["from"] = "uds:/tmp/not-this-receiver.sock".into();
        let phone = json!({ "msgV": 1, "type": "phone-input", "msg_id": random_uuid(), "from": f.address, "session_id": f.peer_id, "text": "x" });
        for request in [
            with(json!({}), other),
            with(json!({}), phone),
            with(json!({ "socketPath": "/tmp/not-the-peer.sock" }), good.clone()),
            with(json!({ "procStart": "Thu Jan  1 00:00:00 2026" }), good.clone()),
            with(json!({ "procStart": null }), good.clone()),
            with(json!({ "sessionId": random_uuid() }), good.clone()),
            with(json!({ "frames": [] }), good.clone()),
            with(json!({ "frames": vec![good.clone(); 201] }), good.clone()),
        ] {
            assert_eq!(f.ask(request.clone()).await, json!({ "error": FAILED }), "{request}");
        }
        f.handlers.is_closing.set(true);
        assert_eq!(f.ask(with(json!({}), good)).await, json!({ "written": false }));
        assert_eq!(contents(&f.frames), ["outbound probe"]);
        // The good requests, and not the ones that were refused before.
        assert_eq!(f.handlers.requests.get(), 2);
        f.close().await;
    });
}

#[test]
fn the_outbox_sends_only_receipts_and_idle_notices_to_a_proxy_row() {
    run(async {
        let f = pair().await;
        f.record(json!({ "entrypoint": "asb-relay" }));
        let target = json!({ "sessionId": f.peer_id, "socketPath": f.peer_path(), "procStart": f.peer_start });
        let receipt = json!({ "msgV": 1, "type": "control", "from": f.address, "action": "peer_message_status", "orig_msg_id": random_uuid(),
            "status": "delivered" });
        let idle = json!({ "msgV": 1, "type": "control", "from": f.address, "action": "peer_idle_notice", "orig_msg_id": random_uuid(),
            "state": "idle" });
        let with = |frames: Value| merged(target.clone(), &json!({ "frames": frames }));
        assert_eq!(f.ask(with(json!([receipt, idle]))).await, json!({ "written": true }));
        until(|| (f.frames.borrow().len() == 2).then_some(())).await;
        let refused = json!({ "refused": "A relay proxy row takes only receipts and idle notices. Nothing sent." });
        assert_eq!(f.ask(with(json!([f.message("straight to the proxy row")]))).await, refused);
        assert_eq!(f.ask(with(json!([receipt, f.message("x")]))).await, refused);
        for change in [
            json!({ "sessionId": random_uuid() }),
            json!({ "procStart": "Thu Jan  1 00:00:00 2026" }),
            json!({ "procStart": null }),
            json!({ "socketPath": "/tmp/not-the-proxy-row.sock" }),
        ] {
            assert_eq!(f.ask(merged(with(json!([receipt])), &change)).await, json!({ "error": FAILED }));
        }
        pause(50).await;
        assert_eq!(f.frames.borrow().len(), 2);
        assert!(find_peer(&f.config_dir, &f.peer_id).is_err());
        f.close().await;
    });
}

#[test]
fn desktop_registry_parsing_keeps_host_session_id_and_bindings_accept_only_local_uuid_host_ids() {
    run(async {
        let f = pair().await;
        let host = format!("local_{}", random_uuid());
        f.record(json!({ "entrypoint": "claude-desktop-3p", "hostSessionId": host }));
        assert_eq!(f.peer().host_session_id.as_ref(), Some(&host));
        let parse = |host: Value| Binding::parse(&f.binding(&random_uuid(), json!({ "hostSessionId": host })).into());
        assert_eq!(parse(json!(host)).unwrap().host_session_id, Some(host.clone()));
        for wrong in [
            json!(""),
            json!(random_uuid()),
            json!("local_x"),
            json!(format!("{host}\n")),
            json!(format!("{host}/x")),
            json!(1),
            json!(null),
        ] {
            assert_eq!(parse(wrong), None);
        }
        f.close().await;
    });
}

fn refused(result: Result<bool, SendError>) -> (String, Option<&'static str>) {
    match result {
        Err(SendError::Refused(refused)) => (refused.message, refused.code),
        result => panic!("{result:?}"),
    }
}

#[test]
fn desktop_bound_peer_and_send_bound_reject_another_or_missing_host_id_before_the_first_byte() {
    run(async {
        let f = pair().await;
        let host = format!("local_{}", random_uuid());
        let msg_id = random_uuid();
        let binding = Binding::parse(&f.binding(&msg_id, json!({ "hostSessionId": host })).into()).unwrap();
        let sender =
            Sender { address: &f.address, name: "test", session_id: &random_uuid(), mode: "prompting", token: None };
        let frames = [user_frame(&f.peer_id, &sender, &msg_id, &"host check".into(), &[])];
        let send =
            async |frames: &[Lossless], open: bool| send_bound(&f.config_dir, &binding, frames, &|| Ok(open)).await;
        let bound = || bound_peer(&f.config_dir, &binding).unwrap();
        f.record(json!({ "entrypoint": "claude-desktop", "hostSessionId": host }));
        assert_eq!(bound().unwrap().host_session_id.as_ref(), Some(&host));
        assert!(send(&frames, true).await.unwrap());
        until(|| (!f.frames.borrow().is_empty()).then_some(())).await;
        const CHANGED: &str = "The target session changed after ASB found it. Nothing sent (target-changed).";
        for changed in [json!({}), json!({ "hostSessionId": format!("local_{}", random_uuid()) })] {
            f.record(changed);
            assert_eq!(bound(), None);
            assert_eq!(refused(send(&frames, true).await), (CHANGED.into(), Some("target-changed")));
        }
        // The row changes while the connect waits for its turn: the last check sees it.
        f.record(json!({ "hostSessionId": host }));
        let (result, ()) = tokio::join!(send(&frames, true), async { f.record(json!({})) });
        assert_eq!(refused(result), (CHANGED.into(), Some("target-changed")));
        f.record(json!({ "hostSessionId": host }));
        let stopped = "The receiver of this task stopped before the write. Nothing sent (receiver-stopped).";
        assert_eq!(refused(send(&frames, false).await), (stopped.into(), Some("receiver-stopped")));
        // Another message ID, another session, a frame of no known form, and no frame.
        let with = |change: Value| Lossless::from(merged(frames[0].to_value(), &change));
        for wrong in [
            vec![with(json!({ "msg_id": random_uuid() }))],
            vec![frames[0].clone(), with(json!({ "session_id": random_uuid() }))],
            vec![frames[0].clone(), with(json!({ "msgV": 2 }))],
            vec![],
        ] {
            assert_eq!(refused(send(&wrong, true).await).1, Some("target-changed"));
        }
        pause(50).await;
        assert_eq!(f.frames.borrow().len(), 1);
        // A binding without the new key keeps the old behavior.
        let old = Binding::parse(&f.binding(&random_uuid(), json!({})).into()).unwrap();
        assert!(bound_peer(&f.config_dir, &old).unwrap().is_some());
        // A phone frame needs a receiver that takes it.
        let msg_id = binding.msg_id.clone();
        let phone = json!({ "msgV": 1, "type": "phone-input", "msg_id": msg_id, "from": f.address, "session_id": f.peer_id, "text": "x" });
        let phone = [Lossless::from(phone)];
        assert_eq!(refused(send(&phone, true).await).1, Some("target-changed"));
        f.record(json!({ "hostSessionId": host, "entrypoint": "codex-asb-bridge", "peerFeatures": ["phone-input"] }));
        assert!(send(&phone, true).await.unwrap());
        // After the first byte, an error is no refusal: the outcome is not known.
        f.peer_inbox.close().await.unwrap();
        assert_eq!(refused(send(&phone, true).await).1, Some("target-changed"));
    });
}

/// The requests of `B4` and `B9` with no database, and the functions of the asking side.
#[test]
fn the_outbox_refuses_a_bound_request_with_any_changed_field_and_applies_an_exact_receipt() {
    run(async {
        let f = pair().await;
        let msg_id = random_uuid();
        let mut message = f.message("bound probe");
        message["msg_id"] = msg_id.clone().into();
        let ask =
            async |change: Value| f.ask(json!({ "binding": f.binding(&msg_id, change), "frames": [message] })).await;
        for (change, code) in [
            (json!({ "registryHome": f.root }), "target-changed"),
            (json!({ "runtimeSessionId": random_uuid() }), "target-changed"),
            (json!({ "pid": std::process::id() }), "target-changed"),
            (json!({ "procStart": "another start" }), "target-changed"),
            (json!({ "messagingSocketPath": format!("{}/x.sock", f.root) }), "target-changed"),
            (json!({ "msgId": random_uuid() }), "target-changed"),
            (json!({ "expiresAtMs": js::now_ms() - 1 }), "binding-expired"),
        ] {
            let reply = ask(change).await;
            assert!(reply["refused"].as_str().unwrap().ends_with(&format!("Nothing sent ({code}).")), "{reply}");
        }
        assert_eq!(ask(json!({ "extra": 1 })).await, json!({ "error": FAILED }));
        let request = json!({ "binding": f.binding(&msg_id, json!({})), "frames": [message], "sessionKey": 1 });
        assert_eq!(f.ask(request).await, json!({ "error": FAILED }));
        assert_eq!(f.frames.borrow().len(), 0);
        assert_eq!(ask(json!({})).await, json!({ "written": true }));

        let binding = Binding::parse(&f.binding(&msg_id, json!({})).into()).unwrap();
        let frames = [Lossless::from(message.clone())];
        assert!(send_bound_via_receiver(&f.config_dir, &f.receiver, &binding, &frames).await.unwrap());
        assert!(send_via_receiver(&f.config_dir, &f.receiver, &f.peer(), &frames).await.unwrap());
        f.handlers.is_closing.set(true);
        let result = send_bound_via_receiver(&f.config_dir, &f.receiver, &binding, &frames).await;
        let stopped = "The receiver of this task stopped before the write. Nothing sent (receiver-stopped).";
        // The code is only in the text here, as in the baseline.
        assert_eq!(refused(result), (stopped.into(), None));
        assert!(!send_via_receiver(&f.config_dir, &f.receiver, &f.peer(), &frames).await.unwrap());

        let requests = f.handlers.requests.get();
        refresh_receiver(&f.config_dir, &f.receiver).await.unwrap();
        assert_eq!(f.handlers.requests.get(), requests + 1);
        let receipt = json!({ "runtimeSessionId": random_uuid(), "pid": 7, "procStart": "1", "reference": "asb:x", "msgIds": [msg_id],
            "status": "expired", "status_detail": "refused" });
        assert_eq!(f.ask(json!({ "exactReceipt": receipt })).await, json!({ "applied": 1 }));
        assert_eq!(f.handlers.receipts.borrow()[0].status_detail, Some("refused".into()));
        for change in [json!({ "extra": 1 }), json!({ "reference": "codex:x" }), json!({ "msgIds": [] })] {
            assert_eq!(
                f.ask(json!({ "exactReceipt": merged(receipt.clone(), &change) })).await,
                json!({ "error": FAILED })
            );
        }
        // With no outbox, a bound send is a proved not-sent, and the other error names the file.
        f.outbox.close().await.unwrap();
        assert_eq!(
            refused(send_bound_via_receiver(&f.config_dir, &f.receiver, &binding, &frames).await).1,
            Some("receiver-stopped")
        );
        let error = refresh_receiver(&f.config_dir, &f.receiver).await.unwrap_err().to_string();
        let path = outbox_path(&f.receiver.messaging_socket_path, Platform::CURRENT).unwrap();
        assert_eq!(error, format!("ENOENT: no such file or directory, lstat '{path}'"));
    });
}

/// The inbox part of the baseline test, whose Bridge then delivers the frames.
#[test]
fn leading_auth_lines_are_ignored_and_priority_now_later_and_next_deliver_alike() {
    run(async {
        let f = pair().await;
        let mut lines = js::stringify(&json!({ "type": "auth", "token": "0123456789abcdef0123456789abcdef" })) + "\n";
        for priority in ["now", "later", "next"] {
            lines += &(js::stringify(&merged(f.message(priority), &json!({ "priority": priority }))) + "\n");
        }
        let mut socket = UnixStream::connect(f.peer_path()).await.unwrap();
        socket.write_all(lines.as_bytes()).await.unwrap();
        until(|| (f.frames.borrow().len() == 3).then_some(())).await;
        assert_eq!(contents(&f.frames), ["now", "later", "next"]);
        f.close().await;
    });
}

/// The first part of `the receiver refuses an exhausted outgoing burst`, and what a receipt does to the budget.
#[test]
fn an_exhausted_burst_is_a_refusal_with_no_byte_and_a_held_message_gives_its_token_back() {
    run(async {
        let f = pair().await;
        let peer = f.peer();
        let messages: Vec<Lossless> = (0..30).map(|index| f.message(&format!("message {index}")).into()).collect();
        let send = async |frames: &[Lossless]| send_frames(&f.config_dir, &peer, frames, SendOptions::default()).await;
        // One message too many takes no token.
        let many = [&messages[..], &messages[..1]].concat();
        assert!(refused(send(&many).await).0.contains("Nothing sent"));
        assert!(send(&messages).await.unwrap());
        assert_eq!(
            refused(send(&messages[..1]).await).0,
            "Too many messages to this session just now: its 30-message burst budget is exhausted. Nothing sent; batch the remaining text or wait."
        );
        account_receipt(&peer, "held", "socket-written");
        assert!(send(&messages[..1]).await.unwrap());
        account_receipt(&peer, "held", "socket-written");
        account_receipt(&peer, "delivered", "held");
        assert!(send(&messages[..1]).await.is_err());
        // A control frame needs none.
        let notice = json!({ "msgV": 1, "type": "control", "from": f.address, "action": "notify_when_idle", "msg_id": random_uuid() });
        assert!(send(&[notice.into()]).await.unwrap());
        until(|| (f.frames.borrow().len() == 32).then_some(())).await;
        // A send that ends before its first byte gives the token back.
        account_receipt(&peer, "held", "socket-written");
        for _ in 0..3 {
            let options = SendOptions { can_write: Some(&|| Ok(false)), ..SendOptions::default() };
            assert!(!send_frames(&f.config_dir, &peer, &messages[..1], options).await.unwrap());
        }
        assert!(send(&messages[..1]).await.unwrap());
        assert_eq!(peer_address(&f.peer_path()), f.peer_inbox.address);
        f.close().await;
    });
}

#[test]
fn can_write_errors_abort_before_first_byte_and_return_budget() {
    run(async {
        let f = pair().await;
        let peer = f.peer();
        let messages: Vec<Lossless> = (0..30).map(|index| f.message(&format!("burst {index}")).into()).collect();
        // Exhaust 30 tokens, return 1 token via a held receipt, then fail can_write 3 times.
        assert!(send_frames(&f.config_dir, &peer, &messages, SendOptions::default()).await.unwrap());
        until(|| (f.frames.borrow().len() == 30).then_some(())).await;
        account_receipt(&peer, "held", "socket-written");
        for _ in 0..3 {
            let options = SendOptions {
                can_write: Some(&|| Err(io::Error::other("database is locked"))),
                ..SendOptions::default()
            };
            let err = send_frames(&f.config_dir, &peer, &messages[..1], options).await.unwrap_err();
            assert!(
                matches!(err, SendError::Failed(ref io_err) if io_err.to_string() == "database is locked"),
                "{err:?}"
            );
        }
        // Nothing was written during the errors and the 1 token is still available.
        pause(40).await;
        assert_eq!(f.frames.borrow().len(), 30);
        assert!(send_frames(&f.config_dir, &peer, &messages[..1], SendOptions::default()).await.unwrap());
        until(|| (f.frames.borrow().len() == 31).then_some(())).await;

        // Outbox session request returns generic error and writes nothing when can_write fails.
        account_receipt(&peer, "held", "socket-written");
        f.handlers.fail_can_write.set(true);
        let target = json!({ "sessionId": f.peer_id, "socketPath": f.peer_path(), "procStart": f.peer_start,
            "frames": [f.message("outbox can_write fail")] });
        assert_eq!(f.ask(target).await, json!({ "error": FAILED }));
        f.handlers.fail_can_write.set(false);

        // send_bound refuses with target-changed and writes nothing when can_write fails.
        account_receipt(&peer, "held", "socket-written");
        let msg_id = random_uuid();
        let binding = Binding::parse(&f.binding(&msg_id, json!({})).into()).unwrap();
        let sender =
            Sender { address: &f.address, name: "test", session_id: &random_uuid(), mode: "prompting", token: None };
        let bound_frames = [user_frame(&f.peer_id, &sender, &msg_id, &"bound fail".into(), &[])];
        let result =
            send_bound(&f.config_dir, &binding, &bound_frames, &|| Err(io::Error::other("database is locked"))).await;
        assert_eq!(
            refused(result),
            (
                "The target session changed after ASB found it. Nothing sent (target-changed).".into(),
                Some("target-changed")
            )
        );
        pause(40).await;
        assert_eq!(f.frames.borrow().len(), 31);
        f.close().await;
    });
}
