//! Codex Desktop IPC: edge cases, and a real transport.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asb_bridge::codex_ipc::permission_mode;
use asb_core::js::Lossless;
use serde_json::json;

#[test]
fn permission_mode_table_for_every_approval_policy_and_sandbox_type() {
    let sandboxes = [
        ("dangerFullAccess", "bypass"),
        ("workspaceWrite", "prompting"),
        ("readOnly", "prompting"),
        ("externalSandbox", "prompting"),
        ("somethingNew", "unknown"),
    ];
    for approval_policy in [json!("never"), json!("on-request"), json!("untrusted"), json!({ "granular": {} })] {
        let is_never = approval_policy == json!("never");
        for (kind, never_expected) in sandboxes {
            let perms = Lossless::from(json!({ "approvalPolicy": approval_policy, "sandboxPolicy": { "type": kind } }));
            let expected = if is_never { never_expected } else { "prompting" };
            assert_eq!(permission_mode(Some(&perms)), expected);
        }
        let no_sandbox = Lossless::from(json!({ "approvalPolicy": approval_policy }));
        assert_eq!(permission_mode(Some(&no_sandbox)), if is_never { "unknown" } else { "prompting" });
    }
    assert_eq!(permission_mode(None), "unknown");
}

#[cfg(unix)]
mod unix_tests {
    use super::*;

    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Duration;

    use asb_bridge::bridge::Bridge;
    use asb_bridge::codex_ipc::inputs::{Input, Inputs, LatestInput};
    use asb_bridge::codex_ipc::{
        DesktopConnection, deliver_to_desktop, read_desktop_cwd, read_desktop_inputs, read_desktop_runtime,
        watch_desktop,
    };
    use asb_bridge::host::{Delivered, DeliveryError, Runtime, Target};
    use asb_bridge::peer::{FrameKind, inbox, socket_path};
    use asb_bridge::platform::process_start;
    use asb_core::js;
    use asb_core::process::random_uuid;
    use serde_json::Value;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::mpsc;
    use tokio::task::{JoinHandle, spawn_local};

    use crate::support::{Frames, collect, env, make_dir, pause, run, temporary, text, until, write};

    #[derive(Clone)]
    struct FakeDesktop {
        _root: Rc<TempDir>,
        root: String,
        path: String,
        thread_id: String,
        turn_id: String,
        state: Rc<RefCell<FakeDesktopState>>,
        accept_handle: Rc<RefCell<Option<JoinHandle<()>>>>,
    }

    struct FakeDesktopState {
        runtime_type: String,
        active_flags: Option<Vec<String>>,
        permissions: Value,
        history: Value,
        drop_ack: bool,
        end_before_steer: bool,
        stalled_method: Option<String>,
        submission_reply: Option<Value>,
        submissions: Vec<(String, Value)>,
        requests: Vec<Value>,
        clients: Vec<mpsc::UnboundedSender<Vec<u8>>>,
    }

    fn frame_json(value: &Value) -> Vec<u8> {
        let body = js::stringify(value);
        let len = body.len() as u32;
        let mut out = Vec::with_capacity(4 + body.len());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(body.as_bytes());
        out
    }

    impl FakeDesktop {
        async fn start(initial_state: &str, drop_ack: bool, end_before_steer: bool) -> Self {
            let folder = temporary("desktop-test-");
            let root = text(folder.path());
            let ipc_dir = format!("{root}/ipc");
            make_dir(&ipc_dir);
            let path = format!("{ipc_dir}/ipc.sock");
            let listener = UnixListener::bind(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

            let thread_id = random_uuid();
            let turn_id = random_uuid();
            let state = Rc::new(RefCell::new(FakeDesktopState {
                runtime_type: initial_state.to_owned(),
                active_flags: None,
                permissions: json!({ "approvalPolicy": "on-request", "sandboxPolicy": { "type": "workspaceWrite" } }),
                history: json!({ "turns": [], "turnHistory": { "kind": "legacy" } }),
                drop_ack,
                end_before_steer,
                stalled_method: None,
                submission_reply: None,
                submissions: Vec::new(),
                requests: Vec::new(),
                clients: Vec::new(),
            }));

            let st = Rc::clone(&state);
            let tid = thread_id.clone();
            let trn = turn_id.clone();
            let cwd = root.clone();
            let accept_handle = spawn_local(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let st = Rc::clone(&st);
                    let tid = tid.clone();
                    let trn = trn.clone();
                    let cwd = cwd.clone();
                    spawn_local(async move {
                        serve_desktop_client(stream, st, tid, trn, cwd).await;
                    });
                }
            });

            Self {
                _root: Rc::new(folder),
                root,
                path,
                thread_id,
                turn_id,
                state,
                accept_handle: Rc::new(RefCell::new(Some(accept_handle))),
            }
        }

        fn status_json(&self) -> Value {
            let st = self.state.borrow();
            match &st.active_flags {
                Some(flags) => json!({ "type": st.runtime_type, "activeFlags": flags }),
                None => json!({ "type": st.runtime_type }),
            }
        }

        fn announce(&self) {
            let packet = json!({
                "type": "broadcast",
                "sourceClientId": "owner",
                "method": "thread-stream-state-changed",
                "version": 11,
                "params": {
                    "conversationId": self.thread_id,
                    "change": {
                        "type": "patches",
                        "patches": [
                            { "op": "replace", "path": ["threadRuntimeStatus"], "value": self.status_json() },
                            { "op": "replace", "path": ["currentPermissions"], "value": self.state.borrow().permissions }
                        ]
                    }
                }
            });
            let bytes = frame_json(&packet);
            self.state.borrow_mut().clients.retain(|tx| tx.send(bytes.clone()).is_ok());
        }

        fn send_raw_bytes(&self, bytes: Vec<u8>) {
            self.state.borrow_mut().clients.retain(|tx| tx.send(bytes.clone()).is_ok());
        }

        fn set_history(&self, value: Value) {
            let mut base = json!({ "turns": [], "turnHistory": { "kind": "legacy" } });
            if let (Some(dst), Some(src)) = (base.as_object_mut(), value.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
            self.state.borrow_mut().history = base;
        }

        fn set_permissions(&self, value: Value) {
            self.state.borrow_mut().permissions = value;
            self.announce();
        }

        fn set_state(&self, value: &str, flags: Option<Vec<&str>>) {
            {
                let mut st = self.state.borrow_mut();
                st.runtime_type = value.to_owned();
                st.active_flags = flags.map(|f| f.into_iter().map(str::to_owned).collect());
            }
            self.announce();
        }

        fn set_submission_reply(&self, value: Value) {
            self.state.borrow_mut().submission_reply = Some(value);
        }

        fn stall_at(&self, method: &str) {
            self.state.borrow_mut().stalled_method = Some(method.to_owned());
        }

        fn submissions(&self) -> Vec<(String, Value)> {
            self.state.borrow().submissions.clone()
        }

        fn close(self) {
            if let Some(h) = self.accept_handle.borrow_mut().take() {
                h.abort();
            }
            self.state.borrow_mut().clients.clear();
        }
    }

    async fn serve_desktop_client(
        stream: UnixStream,
        state: Rc<RefCell<FakeDesktopState>>,
        thread_id: String,
        turn_id: String,
        cwd: String,
    ) {
        let (mut reader, mut writer) = stream.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        state.borrow_mut().clients.push(tx.clone());
        let w_task = spawn_local(async move {
            while let Some(bytes) = rx.recv().await {
                if writer.write_all(&bytes).await.is_err() {
                    break;
                }
            }
        });

        let mut buf = Vec::<u8>::new();
        let mut tmp = vec![0u8; 64 * 1024];
        while let Ok(n) = reader.read(&mut tmp).await {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            while buf.len() >= 4 {
                let size = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                if buf.len() < 4 + size {
                    break;
                }
                let body = buf[4..4 + size].to_vec();
                buf.drain(..4 + size);
                let req: Value = serde_json::from_slice(&body).unwrap();
                state.borrow_mut().requests.push(req.clone());
                let method = req["method"].as_str().unwrap_or("");
                let req_id = req["requestId"].as_str().map(str::to_owned);
                if state.borrow().stalled_method.as_deref() == Some(method) {
                    continue;
                }
                let reply = |result: Value| {
                    let _ = tx.send(frame_json(&json!({
                        "type": "response",
                        "requestId": req_id,
                        "handledByClientId": "owner",
                        "resultType": "success",
                        "result": result
                    })));
                };
                if method == "initialize" {
                    reply(json!({ "clientId": "test-client" }));
                } else if method == "thread-owner-discovery" {
                    reply(json!({ "supportsUntrustedAppInput": true }));
                } else if method == "thread-stream-following-changed" {
                    if !req["params"]["following"].as_bool().unwrap_or(false) {
                        continue;
                    }
                    let (status_val, perms, hist) = {
                        let st = state.borrow();
                        let status_val = match &st.active_flags {
                            Some(flags) => json!({ "type": st.runtime_type, "activeFlags": flags }),
                            None => json!({ "type": st.runtime_type }),
                        };
                        (status_val, st.permissions.clone(), st.history.clone())
                    };
                    let mut conv = json!({
                        "cwd": cwd,
                        "threadRuntimeStatus": status_val,
                        "currentPermissions": perms
                    });
                    if let (Some(dst), Some(src)) = (conv.as_object_mut(), hist.as_object()) {
                        for (k, v) in src {
                            dst.insert(k.clone(), v.clone());
                        }
                    }
                    let _ = tx.send(frame_json(&json!({
                        "type": "broadcast",
                        "sourceClientId": "owner",
                        "method": "thread-stream-state-changed",
                        "version": 11,
                        "params": {
                            "conversationId": thread_id,
                            "change": { "type": "snapshot", "conversationState": conv }
                        }
                    })));
                } else if req["type"].as_str() == Some("client-discovery-response") {
                    // Recorded in requests above.
                } else {
                    let end_before_steer = state.borrow().end_before_steer;
                    if method == "thread-follower-steer-turn" && end_before_steer {
                        state.borrow_mut().runtime_type = "idle".into();
                        let _ = tx.send(frame_json(&json!({
                            "type": "response",
                            "requestId": req_id,
                            "resultType": "error",
                            "error": format!("Cannot steer conversation {thread_id} because its active turn already ended")
                        })));
                        continue;
                    }
                    state.borrow_mut().submissions.push((method.to_owned(), req["params"].clone()));
                    let (drop_ack, custom, is_active) = {
                        let st = state.borrow();
                        (st.drop_ack, st.submission_reply.clone(), st.runtime_type == "active")
                    };
                    if drop_ack {
                        drop(tx);
                        w_task.abort();
                        return;
                    }
                    if let Some(mut rep) = custom {
                        rep.as_object_mut().unwrap().insert("type".into(), json!("response"));
                        rep.as_object_mut().unwrap().insert("requestId".into(), json!(req_id));
                        let _ = tx.send(frame_json(&rep));
                    } else if is_active {
                        reply(json!({ "result": { "turnId": turn_id } }));
                    } else {
                        reply(json!({ "result": { "turn": { "id": turn_id } } }));
                    }
                }
            }
        }
        w_task.abort();
    }

    #[test]
    fn only_committed_input_continues_peer_context_and_pending_steering_cannot_replace_newer_user_input() {
        run(async {
            let desktop = FakeDesktop::start("active", false, false).await;
            let peer = random_uuid();
            let server_id = random_uuid();
            let user_id = random_uuid();
            let user = json!({ "type": "userMessage", "id": user_id, "clientId": null });
            let steering = json!({
                "type": "steeringUserMessage", "id": peer, "clientUserMessageId": peer,
                "status": "accepted", "serverUserMessageId": null
            });
            desktop.set_history(json!({ "turns": [{ "items": [user, steering] }] }));
            assert_eq!(
                read_desktop_inputs(&desktop.path, &desktop.thread_id, None).await.unwrap().latest,
                LatestInput::Input(Input { id: user_id.clone(), client_id: None })
            );

            let committed_steering = json!({
                "type": "steeringUserMessage", "id": peer, "clientUserMessageId": peer,
                "status": "accepted", "serverUserMessageId": server_id
            });
            desktop.set_history(json!({
                "turns": [{ "items": [user, committed_steering, { "type": "steered", "id": server_id }] }]
            }));
            let expected_input = Input { id: server_id.clone(), client_id: Some(peer.clone()) };
            assert_eq!(
                read_desktop_inputs(&desktop.path, &desktop.thread_id, None).await.unwrap(),
                Inputs {
                    latest: LatestInput::Input(expected_input.clone()),
                    consumed: vec![Input { id: user_id.clone(), client_id: None }, expected_input],
                    ..Inputs::default()
                }
            );

            desktop.set_history(json!({
                "turns": [{ "items": [committed_steering, { "type": "steered", "id": server_id }, user] }]
            }));
            assert_eq!(
                read_desktop_inputs(&desktop.path, &desktop.thread_id, None).await.unwrap().latest,
                LatestInput::Input(Input { id: user_id, client_id: None })
            );
            desktop.close();
        });
    }

    #[test]
    fn canonical_history_follows_island_order_and_refuses_incomplete_latest_history() {
        run(async {
            let desktop = FakeDesktop::start("idle", false, false).await;
            let first = json!({ "type": "userMessage", "id": random_uuid(), "clientId": random_uuid() });
            let last_id = random_uuid();
            let last_cid = random_uuid();
            let last = json!({ "type": "userMessage", "id": last_id, "clientId": last_cid });
            let history = json!({
                "entitiesByKey": { "last": { "items": [last] }, "first": { "items": [first] } },
                "islands": [{
                    "entries": [{ "value": "first" }, { "value": "last" }],
                    "olderBoundary": { "status": "exhausted" },
                    "newerBoundary": { "status": "exhausted" }
                }]
            });
            desktop.set_history(json!({ "turns": [], "turnHistory": { "kind": "canonical", "history": history } }));
            assert_eq!(
                read_desktop_inputs(&desktop.path, &desktop.thread_id, None).await.unwrap().latest,
                LatestInput::Input(Input { id: last_id, client_id: Some(last_cid) })
            );

            let mut loading = history.clone();
            loading["islands"][0]["newerBoundary"]["status"] = json!("loading");
            desktop.set_history(json!({ "turns": [], "turnHistory": { "kind": "canonical", "history": loading } }));
            assert_eq!(
                read_desktop_inputs(&desktop.path, &desktop.thread_id, None).await.unwrap().latest,
                LatestInput::Unknown
            );

            let mut empty_islands = history;
            empty_islands["islands"] = json!([]);
            desktop
                .set_history(json!({ "turns": [], "turnHistory": { "kind": "canonical", "history": empty_islands } }));
            assert_eq!(
                read_desktop_inputs(&desktop.path, &desktop.thread_id, None).await.unwrap().latest,
                LatestInput::Unknown
            );
            desktop.close();
        });
    }

    #[test]
    fn never_with_sandbox_is_prompting_and_only_unrestricted_never_is_bypass() {
        run(async {
            let desktop = FakeDesktop::start("idle", false, false).await;
            for kind in ["workspaceWrite", "readOnly", "externalSandbox"] {
                desktop.set_permissions(json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": kind } }));
                assert_eq!(read_desktop_runtime(&desktop.path, &desktop.thread_id).await.unwrap().mode, "prompting");
            }
            desktop
                .set_permissions(json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "dangerFullAccess" } }));
            assert_eq!(read_desktop_runtime(&desktop.path, &desktop.thread_id).await.unwrap().mode, "bypass");
            desktop.set_permissions(json!({ "approvalPolicy": "never" }));
            assert_eq!(read_desktop_runtime(&desktop.path, &desktop.thread_id).await.unwrap().mode, "unknown");
            desktop.close();
        });
    }

    #[test]
    fn desktop_idle_and_active_delivery_keeps_message_and_target_identity() {
        run(async {
            for state in ["idle", "active"] {
                let desktop = FakeDesktop::start(state, false, false).await;
                let msg_id = random_uuid();
                let res = deliver_to_desktop(&desktop.path, &desktop.thread_id, &msg_id, "peer update").await.unwrap();
                assert_eq!(
                    res,
                    Delivered {
                        status: if state == "active" { "steered" } else { "started" }.into(),
                        turn_id: Some(desktop.turn_id.clone()),
                    }
                );
                let subs = desktop.submissions();
                assert_eq!(subs.len(), 1);
                let (method, params) = &subs[0];
                assert_eq!(
                    method,
                    if state == "active" { "thread-follower-steer-turn" } else { "thread-follower-start-turn" }
                );
                assert_eq!(params["conversationId"], desktop.thread_id);
                let input_obj = if state == "active" { params } else { &params["turnStart"]["request"] };
                assert_eq!(input_obj["clientUserMessageId"], msg_id);
                assert_eq!(input_obj["input"][0]["text"], "peer update");
                desktop.close();
            }
        });
    }

    #[test]
    fn desktop_observer_follows_real_status_changes_without_submitting_turns() {
        run(async {
            let desktop = FakeDesktop::start("idle", false, false).await;
            let states = Rc::new(RefCell::new(Vec::<Runtime>::new()));
            let close = watch_desktop(
                &desktop.path,
                &desktop.thread_id,
                Rc::new({
                    let s = Rc::clone(&states);
                    move |rt| {
                        s.borrow_mut().push(rt);
                        Ok(())
                    }
                }),
                Rc::new(|| {}),
            )
            .await
            .unwrap();
            assert_eq!(*states.borrow(), [Runtime::with_approval("idle", "prompting", false)]);

            desktop.set_state("active", None);
            until(|| (states.borrow().last().map(|s| s.status.as_str()) == Some("busy")).then_some(())).await;
            assert_eq!(states.borrow().last(), Some(&Runtime::with_approval("busy", "prompting", false)));

            desktop.set_state("active", Some(vec!["waitingOnApproval"]));
            until(|| (states.borrow().last().and_then(|s| s.approval) == Some(true)).then_some(())).await;
            assert_eq!(states.borrow().last(), Some(&Runtime::with_approval("busy", "prompting", true)));

            desktop.set_state("idle", None);
            until(|| (states.borrow().last().map(|s| s.status.as_str()) == Some("idle")).then_some(())).await;
            assert!(desktop.submissions().is_empty());
            close();
            desktop.close();
        });
    }

    #[test]
    fn large_task_histories_preserve_observation_input_attribution_and_delivery() {
        run(async {
            let desktop = FakeDesktop::start("idle", false, false).await;
            let states = Rc::new(RefCell::new(Vec::<Runtime>::new()));
            let disconnected = Rc::new(Cell::new(false));
            let close = watch_desktop(
                &desktop.path,
                &desktop.thread_id,
                Rc::new({
                    let s = Rc::clone(&states);
                    move |rt| {
                        s.borrow_mut().push(rt);
                        Ok(())
                    }
                }),
                Rc::new({
                    let d = Rc::clone(&disconnected);
                    move || d.set(true)
                }),
            )
            .await
            .unwrap();
            let user_id = random_uuid();
            let big = "x".repeat(17 * 1024 * 1024);
            desktop.set_history(json!({
                "turns": [{
                    "items": [
                        { "type": "agentMessage", "id": random_uuid(), "text": big },
                        { "type": "userMessage", "id": user_id, "clientId": null }
                    ]
                }]
            }));
            desktop.set_state("active", None);
            let inputs = read_desktop_inputs(&desktop.path, &desktop.thread_id, None).await.unwrap();
            assert_eq!(
                inputs,
                Inputs {
                    latest: LatestInput::Input(Input { id: user_id.clone(), client_id: None }),
                    consumed: vec![Input { id: user_id, client_id: None }],
                    ..Inputs::default()
                }
            );
            let delivered =
                deliver_to_desktop(&desktop.path, &desktop.thread_id, &random_uuid(), "reply after a long task")
                    .await
                    .unwrap();
            assert_eq!(delivered, Delivered { status: "steered".into(), turn_id: Some(desktop.turn_id.clone()) });
            desktop.set_state("idle", None);
            until(|| (states.borrow().last().map(|s| s.status.as_str()) == Some("idle")).then_some(())).await;
            assert!(!disconnected.get());
            assert_eq!(desktop.submissions().len(), 1);
            close();
            desktop.close();
        });
    }

    #[test]
    fn lost_ack_explicit_rejection_and_turn_ending_before_steer() {
        run(async {
            // Lost ack does not resend.
            let desktop = FakeDesktop::start("active", true, false).await;
            assert!(
                deliver_to_desktop(&desktop.path, &desktop.thread_id, &random_uuid(), "peer update").await.is_err()
            );
            assert_eq!(desktop.submissions().len(), 1);
            desktop.close();

            // Explicit rejection -> Refused; malformed reply -> Failed (not Refused).
            let desktop = FakeDesktop::start("idle", false, false).await;
            desktop.set_submission_reply(json!({ "resultType": "error", "error": "Peer input rejected" }));
            let err1 =
                deliver_to_desktop(&desktop.path, &desktop.thread_id, &random_uuid(), "rejected").await.unwrap_err();
            assert!(matches!(err1, DeliveryError::Refused(r) if r.0 == "Peer input rejected"));

            desktop.set_submission_reply(json!({ "error": "Malformed response" }));
            let err2 =
                deliver_to_desktop(&desktop.path, &desktop.thread_id, &random_uuid(), "uncertain").await.unwrap_err();
            assert!(matches!(err2, DeliveryError::Failed(_)));
            assert_eq!(desktop.submissions().len(), 2);
            desktop.close();

            // Turn ending before steering starts one new turn after explicit rejection.
            let desktop = FakeDesktop::start("active", false, true).await;
            let res =
                deliver_to_desktop(&desktop.path, &desktop.thread_id, &random_uuid(), "peer update").await.unwrap();
            assert_eq!(res, Delivered { status: "started".into(), turn_id: Some(desktop.turn_id.clone()) });
            assert_eq!(desktop.submissions().len(), 1);
            assert_eq!(desktop.submissions()[0].0, "thread-follower-start-turn");
            desktop.close();
        });
    }

    #[test]
    fn desktop_edge_cases_discovery_version_order_frame_limits_probe_timeout_and_bridge_not_loaded() {
        run(async {
            // 1. client-discovery-request gets { canHandle: false }; foreign thread with version 12 is ignored;
            //    own thread with version 12 errors; bad frame length 0 fails and drops rest of chunk.
            let desktop = FakeDesktop::start("idle", false, false).await;
            let disconnected = Rc::new(Cell::new(false));
            let states = Rc::new(RefCell::new(Vec::<Runtime>::new()));
            let close = watch_desktop(
                &desktop.path,
                &desktop.thread_id,
                Rc::new({
                    let s = Rc::clone(&states);
                    move |rt| {
                        s.borrow_mut().push(rt);
                        Ok(())
                    }
                }),
                Rc::new({
                    let d = Rc::clone(&disconnected);
                    move || d.set(true)
                }),
            )
            .await
            .unwrap();

            desktop.send_raw_bytes(frame_json(&json!({
                "type": "client-discovery-request", "requestId": "disc-1"
            })));
            until(|| {
                desktop
                    .state
                    .borrow()
                    .requests
                    .iter()
                    .any(|r| r["type"] == "client-discovery-response" && r["requestId"] == "disc-1")
                    .then_some(())
            })
            .await;

            // Foreign thread with version 12 -> ignored (no disconnect).
            desktop.send_raw_bytes(frame_json(&json!({
                "type": "broadcast", "sourceClientId": "owner", "method": "thread-stream-state-changed",
                "version": 12, "params": { "conversationId": random_uuid(), "change": { "type": "snapshot" } }
            })));
            // Non-owner sourceClientId -> ignored.
            desktop.send_raw_bytes(frame_json(&json!({
                "type": "broadcast", "sourceClientId": "other-client", "method": "thread-stream-state-changed",
                "version": 12, "params": { "conversationId": desktop.thread_id, "change": { "type": "snapshot" } }
            })));
            pause(30).await;
            assert!(!disconnected.get());

            // Frame length 0 followed by another frame -> errors & drops rest of chunk & disconnects.
            let mut bad_chunk = 0u32.to_le_bytes().to_vec();
            bad_chunk.extend_from_slice(&frame_json(
                &json!({ "type": "client-discovery-request", "requestId": "after-zero" }),
            ));
            desktop.send_raw_bytes(bad_chunk);
            until(|| disconnected.get().then_some(())).await;
            assert!(!desktop.state.borrow().requests.iter().any(|r| r["requestId"] == "after-zero"));
            close();
            desktop.close();

            // 2. read_desktop_cwd probe timeout returns "Desktop probe timed out".
            let desktop = FakeDesktop::start("idle", false, false).await;
            desktop.stall_at("thread-owner-discovery");
            let err = read_desktop_cwd(&desktop.path, &desktop.thread_id, Some(60)).await.unwrap_err();
            assert_eq!(err.to_string(), "Desktop probe timed out");
            desktop.close();

            // 3. Second snapshot() while one waits replaces the first; first ends only by its timer.
            let desktop = FakeDesktop::start("idle", false, false).await;
            desktop.stall_at("thread-stream-following-changed");
            let conn = DesktopConnection::new(&desktop.path, &desktop.thread_id, None, Some(100)).unwrap();
            conn.connect().await.unwrap();
            let c1 = conn.clone();
            let first = spawn_local(async move { c1.cwd().await });
            pause(15).await;
            desktop.state.borrow_mut().stalled_method = None;
            let second_cwd = conn.cwd().await.unwrap();
            assert_eq!(second_cwd, desktop.root);
            let first_err = tokio::time::timeout(Duration::from_secs(1), first).await.unwrap().unwrap().unwrap_err();
            assert_eq!(first_err.to_string(), "Desktop snapshot timed out");
            conn.close(false);
            desktop.close();

            // 4. Real Bridge with CodexHost on Desktop IPC: notLoaded refuses before any request,
            //    and a later idle notice arrives once task becomes idle.
            let desktop = FakeDesktop::start("notLoaded", false, false).await;
            let root = temporary("desktop-bridge-");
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
                &json!({
                    "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": socket_path(&peer_inbox.address).unwrap(),
                    "cwd": root_str, "peerProtocol": 1, "peerFeatures": ["notify_idle"], "procStart": peer_start
                }),
            );
            let test_env = env(&[
                ("HOME", &root_str),
                ("XDG_RUNTIME_DIR", &format!("{root_str}/run")),
                ("XDG_STATE_HOME", &state_dir),
                ("CLAUDE_CONFIG_DIR", &config_dir),
            ]);
            let bridge =
                Bridge::open_codex(&desktop.thread_id, &config_dir, &state_dir, &desktop.path, Some(test_env), None)
                    .unwrap();
            bridge.set_target(&Target::desktop(&desktop.path)).unwrap();
            let gen0 = bridge.begin_session(None).unwrap().unwrap();
            bridge.start(&sock_dir, &root_str, Some(&gen0)).await.unwrap();
            let stop = watch_desktop(
                &desktop.path,
                &desktop.thread_id,
                Rc::new({
                    let b = bridge.clone();
                    move |rt| {
                        if let Some(fut) = b.update_runtime(&rt, false)? {
                            spawn_local(fut);
                        }
                        Ok(())
                    }
                }),
                Rc::new(|| {}),
            )
            .await
            .unwrap();

            let msg_id = random_uuid();
            let sub_id = random_uuid();
            let addr = bridge.status().unwrap().to_value()["replyAddress"].as_str().unwrap().to_owned();
            for frame in [
                json!({ "msgV": 1, "type": "user", "msg_id": msg_id, "from": peer_inbox.address, "session_id": desktop.thread_id,
                    "message": { "role": "user", "content": "<cross-session-message from-mode=\"prompting\">\nhello\n</cross-session-message>" } }),
                json!({ "msgV": 1, "type": "control", "action": "notify_when_idle", "msg_id": sub_id, "from": peer_inbox.address }),
            ] {
                let mut s = UnixStream::connect(socket_path(&addr).unwrap()).await.unwrap();
                s.write_all((js::stringify(&frame) + "\n").as_bytes()).await.unwrap();
                s.shutdown().await.unwrap();
            }
            until(|| {
                frames
                    .borrow()
                    .iter()
                    .any(|f| {
                        f.kind == FrameKind::MessageStatus && f.text("orig_msg_id").as_deref() == Some(msg_id.as_str())
                    })
                    .then_some(())
            })
            .await;
            assert!(desktop.submissions().is_empty());
            assert_eq!(bridge.status().unwrap().to_value()["unreadCount"], 0);

            desktop.set_state("idle", None);
            until(|| {
                frames
                    .borrow()
                    .iter()
                    .any(|f| {
                        f.kind == FrameKind::IdleNotice && f.text("orig_msg_id").as_deref() == Some(sub_id.as_str())
                    })
                    .then_some(())
            })
            .await;

            stop();
            bridge.close().await.unwrap();
            peer_inbox.close().await.unwrap();
            desktop.close();
        });
    }

    #[test]
    fn real_codex_bridge_protocol_desktop_headers_large_history_refusal_malformed_and_input_check() {
        run(async {
            // 1. desktop path: peer header line + bare body + name sanitization.
            let desktop = FakeDesktop::start("idle", false, false).await;
            let root = temporary("desktop-proto-");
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
            let peer_path = socket_path(&peer_inbox.address).unwrap();
            let rename = |name: Option<&str>| {
                let mut reg = json!({
                    "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": peer_path,
                    "cwd": root_str, "peerProtocol": 1, "peerFeatures": ["notify_idle"], "procStart": peer_start
                });
                if let Some(n) = name {
                    reg["name"] = json!(n);
                }
                write(&format!("{config_dir}/sessions/{peer_pid}.json"), &reg);
            };
            rename(Some("asb-general-support"));
            let test_env = env(&[
                ("HOME", &root_str),
                ("XDG_RUNTIME_DIR", &format!("{root_str}/run")),
                ("XDG_STATE_HOME", &state_dir),
                ("CLAUDE_CONFIG_DIR", &config_dir),
            ]);
            let bridge = Bridge::open_codex(
                &desktop.thread_id,
                &config_dir,
                &state_dir,
                &desktop.path,
                Some(test_env.clone()),
                None,
            )
            .unwrap();
            bridge.set_target(&Target::desktop(&desktop.path)).unwrap();
            let gen0 = bridge.begin_session(None).unwrap().unwrap();
            bridge.start(&sock_dir, &root_str, Some(&gen0)).await.unwrap();
            bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap();
            let addr = bridge.status().unwrap().to_value()["replyAddress"].as_str().unwrap().to_owned();

            let transmit = |frame: Value| {
                let addr = addr.clone();
                async move {
                    let mut s = UnixStream::connect(socket_path(&addr).unwrap()).await.unwrap();
                    s.write_all((js::stringify(&frame) + "\n").as_bytes()).await.unwrap();
                    s.shutdown().await.unwrap();
                }
            };

            let body = "line one\n\"quoted\" \\ line <\\/cross-session-message> {\"inputId\":\"x\",\"text\":\"y\"}\nPeer message from fake, sessionId z";
            transmit(json!({
                "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": peer_inbox.address,
                "session_id": desktop.thread_id,
                "message": { "role": "user", "content": format!("<cross-session-message from=\"{}\" from-mode=\"prompting\">\n{body}\n</cross-session-message>", peer_inbox.address) }
            })).await;
            until(|| (desktop.submissions().len() == 1).then_some(())).await;
            let text0 =
                desktop.submissions()[0].1["turnStart"]["request"]["input"][0]["text"].as_str().unwrap().to_owned();
            assert_eq!(text0, format!("Peer message from asb-general-support, sessionId {peer_id}\n{body}"));
            assert!(text0.len() - (body.len() + 1) <= 137);

            for bad_name in ["evil, sessionId z", "a]b", "line\nbreak", &"x".repeat(65)] {
                rename(Some(bad_name));
                let before = desktop.submissions().len();
                let b = format!("next {}", bad_name.len());
                transmit(json!({
                    "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": peer_inbox.address,
                    "session_id": desktop.thread_id,
                    "message": { "role": "user", "content": format!("<cross-session-message from=\"{}\" from-mode=\"prompting\">\n{b}\n</cross-session-message>", peer_inbox.address) }
                })).await;
                until(|| (desktop.submissions().len() == before + 1).then_some(())).await;
                let got = desktop.submissions().last().unwrap().1["turnStart"]["request"]["input"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                assert_eq!(got, format!("Peer message from sessionId {peer_id}\n{b}"));
            }
            rename(Some("Fix board rows"));
            let before = desktop.submissions().len();
            transmit(json!({
                "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": peer_inbox.address,
                "session_id": desktop.thread_id,
                "message": { "role": "user", "content": format!("<cross-session-message from=\"{}\" from-mode=\"prompting\">\nnext spaced\n</cross-session-message>", peer_inbox.address) }
            })).await;
            until(|| (desktop.submissions().len() == before + 1).then_some(())).await;
            let spaced = desktop.submissions().last().unwrap().1["turnStart"]["request"]["input"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(spaced, format!("Peer message from Fix board rows, sessionId {peer_id}\nnext spaced"));

            // 2. 17 MiB task history crosses real Desktop IPC on send_message and receive.
            desktop.set_history(json!({
                "turns": [{ "items": [
                    { "type": "agentMessage", "id": random_uuid(), "text": "x".repeat(17 * 1024 * 1024) },
                    { "type": "userMessage", "id": random_uuid(), "clientId": null }
                ] }]
            }));
            let ping_text = asb_core::js::Units::from("large history ping");
            let _ = bridge.send_message(&peer_id, Some(&ping_text), false).await.unwrap();
            assert!(frames.borrow().iter().any(|f| f.kind == FrameKind::User
                && f.content().is_some_and(|c| c.to_string_lossy().contains("large history ping"))));
            let before = desktop.submissions().len();
            transmit(json!({
                "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": peer_inbox.address,
                "session_id": desktop.thread_id,
                "message": { "role": "user", "content": "<cross-session-message from-mode=\"prompting\">\nlarge history pong\n</cross-session-message>" }
            })).await;
            until(|| (desktop.submissions().len() == before + 1).then_some(())).await;
            assert!(js::stringify(&desktop.submissions().last().unwrap().1).contains("large history pong"));
            desktop.set_history(json!({ "turns": [] }));

            // 3. Desktop refused vs malformed delivery keeps definite refusal separate from unknown.
            desktop.state.borrow_mut().submission_reply =
                Some(json!({ "resultType": "error", "error": "Peer input rejected" }));
            let ref_id = random_uuid();
            transmit(json!({
                "msgV": 1, "type": "user", "msg_id": ref_id, "from": peer_inbox.address,
                "session_id": desktop.thread_id,
                "message": { "role": "user", "content": "<cross-session-message from-mode=\"prompting\">\nrefused\n</cross-session-message>" }
            })).await;
            until(|| {
                frames
                    .borrow()
                    .iter()
                    .any(|f| {
                        f.kind == FrameKind::MessageStatus && f.text("orig_msg_id").as_deref() == Some(ref_id.as_str())
                    })
                    .then_some(())
            })
            .await;
            let ref_row = bridge.status().unwrap().to_value()["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == ref_id)
                .unwrap()
                .clone();
            assert_eq!(ref_row["status"], "dropped");
            assert_eq!(ref_row["drop_reason"], "delivery-refused");

            desktop.state.borrow_mut().submission_reply = Some(json!({ "error": "Malformed response" }));
            let mal_id = random_uuid();
            transmit(json!({
                "msgV": 1, "type": "user", "msg_id": mal_id, "from": peer_inbox.address,
                "session_id": desktop.thread_id,
                "message": { "role": "user", "content": "<cross-session-message from-mode=\"prompting\">\nmalformed\n</cross-session-message>" }
            })).await;
            until(|| {
                bridge.status().unwrap().to_value()["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["id"] == mal_id && r["status"] == "unknown")
                    .then_some(())
            })
            .await;
            assert!(!frames.borrow().iter().any(
                |f| f.kind == FrameKind::MessageStatus && f.text("orig_msg_id").as_deref() == Some(mal_id.as_str())
            ));
            desktop.state.borrow_mut().submission_reply = None;

            bridge.close().await.unwrap();

            // 4. Desktop input check stall and failure drop with one delivery-refused receipt.
            let bridge_short = Bridge::open_codex(
                &desktop.thread_id,
                &config_dir,
                &state_dir,
                &desktop.path,
                Some(test_env),
                Some(150),
            )
            .unwrap();
            bridge_short.set_target(&Target::desktop(&desktop.path)).unwrap();
            let gen1 = bridge_short.begin_session(None).unwrap().unwrap();
            bridge_short.start(&sock_dir, &root_str, Some(&gen1)).await.unwrap();
            bridge_short.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap();
            let addr2 = bridge_short.status().unwrap().to_value()["replyAddress"].as_str().unwrap().to_owned();
            let transmit2 = |frame: Value| {
                let addr2 = addr2.clone();
                async move {
                    let mut s = UnixStream::connect(socket_path(&addr2).unwrap()).await.unwrap();
                    s.write_all((js::stringify(&frame) + "\n").as_bytes()).await.unwrap();
                    s.shutdown().await.unwrap();
                }
            };

            desktop.stall_at("thread-stream-following-changed");
            let stall_id = random_uuid();
            transmit2(json!({
                "msgV": 1, "type": "user", "msg_id": stall_id, "from": peer_inbox.address,
                "session_id": desktop.thread_id,
                "message": { "role": "user", "content": "<cross-session-message from-mode=\"prompting\">\nstalled\n</cross-session-message>" }
            })).await;
            until(|| {
                frames
                    .borrow()
                    .iter()
                    .any(|f| {
                        f.kind == FrameKind::MessageStatus
                            && f.text("orig_msg_id").as_deref() == Some(stall_id.as_str())
                    })
                    .then_some(())
            })
            .await;
            assert_eq!(
                frames
                    .borrow()
                    .iter()
                    .filter(|f| f.kind == FrameKind::MessageStatus
                        && f.text("orig_msg_id").as_deref() == Some(stall_id.as_str()))
                    .count(),
                1
            );

            desktop.state.borrow_mut().stalled_method = None;
            bridge_short.set_target(&Target::desktop(format!("{root_str}/missing.sock"))).unwrap();
            let fail_id = random_uuid();
            transmit2(json!({
                "msgV": 1, "type": "user", "msg_id": fail_id, "from": peer_inbox.address,
                "session_id": desktop.thread_id,
                "message": { "role": "user", "content": "<cross-session-message from-mode=\"prompting\">\nmissing sock\n</cross-session-message>" }
            })).await;
            until(|| {
                frames
                    .borrow()
                    .iter()
                    .any(|f| {
                        f.kind == FrameKind::MessageStatus && f.text("orig_msg_id").as_deref() == Some(fail_id.as_str())
                    })
                    .then_some(())
            })
            .await;
            assert_eq!(
                frames
                    .borrow()
                    .iter()
                    .filter(|f| f.kind == FrameKind::MessageStatus
                        && f.text("orig_msg_id").as_deref() == Some(fail_id.as_str()))
                    .count(),
                1
            );

            bridge_short.close().await.unwrap();
            peer_inbox.close().await.unwrap();
            desktop.close();
        });
    }
}

/// Also on Windows, where the connection is the named pipe of the Codex app.
#[test]
fn p1_desktop_write_queues_second_frame_while_socket_send_buffer_is_full() {
    use std::time::Duration;

    use asb_core::js;
    use asb_core::process::random_uuid;
    use serde_json::Value;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    #[cfg(windows)]
    use tokio::net::windows::named_pipe::{NamedPipeServer as ServerConnection, ServerOptions};
    #[cfg(unix)]
    use tokio::net::{UnixListener, UnixStream as ServerConnection};

    use crate::support::run;
    #[cfg(unix)]
    use crate::support::{temporary, text};

    fn encode_frame(val: &Value) -> Vec<u8> {
        let body = js::stringify(val);
        let mut out = Vec::with_capacity(4 + body.len());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body.as_bytes());
        out
    }

    async fn read_one_frame(stream: &mut ServerConnection, buf: &mut Vec<u8>) -> Value {
        let mut tmp = [0u8; 65_536];
        loop {
            if buf.len() >= 4 {
                let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
                if buf.len() >= 4 + len {
                    let body = buf[4..4 + len].to_vec();
                    buf.drain(..4 + len);
                    return js::parse(&String::from_utf8_lossy(&body)).unwrap();
                }
            }
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0, "unexpected EOF waiting for Desktop IPC frame");
            buf.extend_from_slice(&tmp[..n]);
        }
    }

    run(async {
        #[cfg(unix)]
        let root = temporary("p1-full-sock-");
        #[cfg(unix)]
        let sock_path = format!("{}/ipc.sock", text(root.path()));
        // ASB accepts only this name.
        #[cfg(windows)]
        let sock_path = asb_bridge::platform::CODEX_PIPE.to_owned();
        #[cfg(unix)]
        let listener = UnixListener::bind(&sock_path).unwrap();
        #[cfg(unix)]
        asb_core::safe_file::set_mode(&sock_path, 0o600).unwrap();
        #[cfg(windows)]
        let Ok(pipe) = ServerOptions::new().first_pipe_instance(true).create(&sock_path) else {
            eprintln!("skipped: a Codex app has the pipe");
            return;
        };
        let thread_id = random_uuid();
        let msg_id = random_uuid();
        let turn_id = random_uuid();

        let server_tid = thread_id.clone();
        let server_turn_id = turn_id.clone();
        let server = tokio::task::spawn_local(async move {
            #[cfg(unix)]
            let (mut stream, _) = listener.accept().await.unwrap();
            #[cfg(windows)]
            let mut stream = pipe;
            #[cfg(windows)]
            stream.connect().await.unwrap();
            let mut buf = Vec::new();

            // 1. initialize
            let init = read_one_frame(&mut stream, &mut buf).await;
            assert_eq!(init["method"], "initialize");
            stream
                .write_all(&encode_frame(&json!({
                    "type": "response",
                    "requestId": init["requestId"],
                    "handledByClientId": "owner-1",
                    "resultType": "success",
                    "result": { "clientId": "cli-1" }
                })))
                .await
                .unwrap();

            // 2. thread-owner-discovery from client
            let disc = read_one_frame(&mut stream, &mut buf).await;
            assert_eq!(disc["method"], "thread-owner-discovery");
            stream
                .write_all(&encode_frame(&json!({
                    "type": "response",
                    "requestId": disc["requestId"],
                    "handledByClientId": "owner-1",
                    "resultType": "success",
                    "result": { "supportsUntrustedAppInput": true }
                })))
                .await
                .unwrap();

            // 3. following=true -> reply with idle snapshot
            let follow = read_one_frame(&mut stream, &mut buf).await;
            assert_eq!(follow["method"], "thread-stream-following-changed");
            stream
                .write_all(&encode_frame(&json!({
                    "type": "broadcast",
                    "sourceClientId": "owner-1",
                    "method": "thread-stream-state-changed",
                    "version": 11,
                    "params": {
                        "conversationId": server_tid,
                        "change": {
                            "type": "snapshot",
                            "conversationState": {
                                "cwd": "/tmp",
                                "threadRuntimeStatus": { "type": "idle" },
                                "currentPermissions": { "approvalPolicy": "on-request" }
                            }
                        }
                    }
                })))
                .await
                .unwrap();

            // 4. Pause reading while client writes a 1.5 MiB submit frame that fills the socket buffer,
            // then send a client-discovery-request so the client calls write_packet while write_loop waits.
            tokio::time::sleep(Duration::from_millis(60)).await;
            let probe_id = "server-disc-1";
            stream
                .write_all(&encode_frame(&json!({
                    "type": "client-discovery-request",
                    "requestId": probe_id,
                    "request": { "method": "ping" }
                })))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(40)).await;

            // 5. Now drain frames: we must receive the full big submit AND the discovery response in order.
            let f1 = read_one_frame(&mut stream, &mut buf).await;
            assert_eq!(f1["method"], "thread-follower-start-turn");
            let f2 = read_one_frame(&mut stream, &mut buf).await;
            assert_eq!(f2["type"], "client-discovery-response");
            assert_eq!(f2["requestId"], probe_id);

            stream
                .write_all(&encode_frame(&json!({
                    "type": "response",
                    "requestId": f1["requestId"],
                    "handledByClientId": "owner-1",
                    "resultType": "success",
                    "result": { "result": { "turn": { "id": server_turn_id } } }
                })))
                .await
                .unwrap();
        });

        let conn = asb_bridge::codex_ipc::DesktopConnection::new(&sock_path, &thread_id, None, Some(5_000)).unwrap();
        conn.connect().await.unwrap();
        let big_text = "x".repeat(1_500_000);
        let delivered = conn.submit(&big_text, &msg_id).await.unwrap();
        assert_eq!(delivered.status, "started");
        assert_eq!(delivered.turn_id.as_deref(), Some(turn_id.as_str()));
        conn.close(false);
        server.await.unwrap();
    });
}
