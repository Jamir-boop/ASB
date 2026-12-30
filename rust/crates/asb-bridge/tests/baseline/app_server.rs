//! Ported tests from `bridge/test/app-server.test.ts` (except the hook/revive subprocess test in Step 2),
//! Windows D-107 tests, and real-transport app-server tests from `protocol.test.ts` and `waits.test.ts`.

use std::fs;

use asb_bridge::app_server::{WINDOWS_APP_SERVER_ERROR, loaded_app_server_threads};
use asb_bridge::codex::discover_target;
use asb_bridge::host::Target;
use asb_core::platform::Platform;
use asb_core::process::random_uuid;

use crate::support::{make_dir, run, temporary, text};

/// Verifies D-107 on both Linux and Windows: `check_socket_file` runs first (only `ENOENT` falls back),
/// and an existing socket file fails with `ECONNREFUSED` + `WINDOWS_APP_SERVER_ERROR` without connecting.
#[test]
fn windows_d107_discover_target_and_loaded_threads_never_connect() {
    run(async {
        let root = temporary("codex-win-d107-");
        let root_str = text(root.path());
        let dir = format!("{root_str}/app-server-control");
        make_dir(&dir);
        let ipc_path = r"\\.\pipe\codex-ipc";
        let thread_id = random_uuid();

        // 1. Missing socket -> ENOENT -> discover_target falls back to desktop.
        let target = discover_target(&root_str, ipc_path, &thread_id, Platform::Windows).await.unwrap();
        assert_eq!(target, Target::desktop(ipc_path));

        // 2. Directory at socket path -> "Invalid socket path" -> discover_target propagates the error.
        let sock_path = format!("{dir}/app-server-control.sock");
        make_dir(&sock_path);
        let dir_err = discover_target(&root_str, ipc_path, &thread_id, Platform::Windows).await.unwrap_err();
        assert_eq!(dir_err.to_string(), "Invalid socket path");
        fs::remove_dir(&sock_path).unwrap();

        // 3. Regular file / reparse entry at socket path -> fails with exact D-107 error and code ECONNREFUSED.
        fs::write(&sock_path, b"").unwrap();
        let loaded_err = loaded_app_server_threads(&sock_path, Platform::Windows).await.unwrap_err();
        assert_eq!(loaded_err.code(), Some("ECONNREFUSED"));
        assert_eq!(loaded_err.to_string(), WINDOWS_APP_SERVER_ERROR);

        // discover_target catches ECONNREFUSED and falls back to desktop.
        let fallback = discover_target(&root_str, ipc_path, &thread_id, Platform::Windows).await.unwrap();
        assert_eq!(fallback, Target::desktop(ipc_path));
    });
}

#[cfg(unix)]
mod unix_tests {
    use super::*;

    use std::cell::{Cell, RefCell};
    use std::collections::HashSet;
    use std::io::{self, ErrorKind, Read, Write};
    use std::os::unix::fs::PermissionsExt as _;
    use std::rc::Rc;

    use asb_bridge::abort::AbortSignal;
    use asb_bridge::app_server::{AppServer, AppServerError, WaitForQuestion, with_app_server};
    use asb_bridge::approval::wait_for_question;
    use asb_bridge::bridge::Bridge;
    use asb_bridge::codex::watch_codex;
    use asb_bridge::codex_ipc::inputs::{Input, Inputs, LatestInput};
    use asb_bridge::delivery::peer_header;
    use asb_bridge::engine_client::engine_runtime;
    use asb_bridge::host::{Delivered, Runtime, Target};
    use asb_bridge::peer::{FrameKind, inbox, socket_path};
    use asb_bridge::platform::process_start;
    use asb_core::js;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio::io::{AsyncWriteExt as _, Interest};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::mpsc;
    use tokio::task::{JoinHandle, spawn_local};
    use tungstenite::{Error as WsError, Message, WebSocket, protocol::WebSocketConfig};

    use crate::support::{
        Frames, Reply, accept_ws_unix, collect, env, fake_engine, make_dir, pause, run, temporary, text, until, write,
    };

    struct AsyncUnixIo {
        stream: UnixStream,
        want: Interest,
    }
    impl AsyncUnixIo {
        fn new(stream: UnixStream) -> Self {
            Self { stream, want: Interest::READABLE }
        }
    }
    impl Read for AsyncUnixIo {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.stream.try_read(buf) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.want = Interest::READABLE;
                    Err(e)
                }
                other => other,
            }
        }
    }
    impl Write for AsyncUnixIo {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.stream.try_write(buf) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.want = Interest::WRITABLE;
                    Err(e)
                }
                other => other,
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    enum ClientCmd {
        Send(String),
        Disconnect,
    }

    struct FakeAppServerState {
        state: String,
        active_flags: Vec<String>,
        permissions: Value,
        items: Vec<Value>,
        queue: Vec<Value>,
        loaded: bool,
        unload_after_read: bool,
        drop_ack: bool,
        refuse_submission: bool,
        withhold_ack: bool,
        fail_steer_ended: bool,
        replay: Option<Value>,
        submissions: Vec<Value>,
        requests: Vec<Value>,
        responses: Vec<Value>,
        clients: Vec<mpsc::UnboundedSender<ClientCmd>>,
    }

    #[derive(Clone)]
    struct FakeAppServer {
        _root: Rc<TempDir>,
        root: String,
        path: String,
        thread_id: String,
        turn_id: String,
        state: Rc<RefCell<FakeAppServerState>>,
        accept_handle: Rc<RefCell<Option<JoinHandle<()>>>>,
    }

    impl FakeAppServer {
        async fn start() -> Self {
            let folder = temporary("codex-app-");
            let root = text(folder.path());
            let dir = format!("{root}/app-server-control");
            make_dir(&dir);
            let path = format!("{dir}/app-server-control.sock");
            let listener = UnixListener::bind(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

            let thread_id = random_uuid();
            let turn_id = random_uuid();
            let state = Rc::new(RefCell::new(FakeAppServerState {
                state: "idle".into(),
                active_flags: Vec::new(),
                permissions: json!({ "approvalPolicy": "on-request", "sandboxPolicy": { "type": "workspaceWrite" } }),
                items: Vec::new(),
                queue: Vec::new(),
                loaded: true,
                unload_after_read: false,
                drop_ack: false,
                refuse_submission: false,
                withhold_ack: false,
                fail_steer_ended: false,
                replay: None,
                submissions: Vec::new(),
                requests: Vec::new(),
                responses: Vec::new(),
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
                        serve_ws_client(stream, st, tid, trn, cwd).await;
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

        fn send(&self, packet: &Value) {
            let text = js::stringify(packet);
            self.state.borrow_mut().clients.retain(|tx| tx.send(ClientCmd::Send(text.clone())).is_ok());
        }

        fn notify(&self, method: &str, params: Value) {
            self.send(&json!({ "method": method, "params": params }));
        }

        fn status_json(&self) -> Value {
            let st = self.state.borrow();
            if st.state == "active" {
                json!({ "type": st.state, "activeFlags": st.active_flags })
            } else {
                json!({ "type": st.state })
            }
        }

        fn set_state(&self, value: &str, flags: Vec<&str>) {
            {
                let mut st = self.state.borrow_mut();
                st.state = value.to_owned();
                st.active_flags = flags.into_iter().map(str::to_owned).collect();
            }
            self.notify("thread/status/changed", json!({ "threadId": self.thread_id, "status": self.status_json() }));
        }

        fn set_permissions(&self, value: Value) {
            self.state.borrow_mut().permissions = value.clone();
            self.notify("thread/settings/updated", json!({ "threadId": self.thread_id, "threadSettings": value }));
        }

        fn set_items(&self, items: Vec<Value>) {
            self.state.borrow_mut().items = items;
        }

        fn set_queue(&self, queue: Vec<Value>) {
            self.state.borrow_mut().queue = queue;
            self.notify("thread/queue/changed", json!({ "threadId": self.thread_id }));
        }

        fn set_loaded(&self, loaded: bool) {
            self.state.borrow_mut().loaded = loaded;
        }

        fn disconnect_clients(&self) {
            for tx in self.state.borrow_mut().clients.drain(..) {
                let _ = tx.send(ClientCmd::Disconnect);
            }
        }

        fn request_approval(&self) {
            self.notify("item/commandExecution/requestApproval", json!({ "threadId": self.thread_id }));
            self.send(&json!({
                "id": "approval-1",
                "method": "item/commandExecution/requestApproval",
                "params": { "threadId": self.thread_id }
            }));
        }

        fn close(self) {
            if let Some(h) = self.accept_handle.borrow_mut().take() {
                h.abort();
            }
            self.disconnect_clients();
        }
    }

    async fn serve_ws_client(
        stream: UnixStream,
        state: Rc<RefCell<FakeAppServerState>>,
        thread_id: String,
        turn_id: String,
        cwd: String,
    ) {
        let cfg = WebSocketConfig::default()
            .max_message_size(Some(256 * 1024 * 1024))
            .max_frame_size(Some(256 * 1024 * 1024));
        let Some(mut ws): Option<WebSocket<AsyncUnixIo>> = accept_ws_unix(stream, AsyncUnixIo::new, cfg).await else {
            return;
        };

        let (tx, mut rx) = mpsc::unbounded_channel::<ClientCmd>();
        state.borrow_mut().clients.push(tx.clone());
        let mut need_flush = false;

        loop {
            tokio::select! {
                biased;
                cmd = rx.recv(), if !need_flush => {
                    match cmd {
                        None | Some(ClientCmd::Disconnect) => break,
                        Some(ClientCmd::Send(text)) => {
                            let _ = ws.write(Message::text(text));
                            match ws.flush() {
                                Ok(()) => need_flush = false,
                                Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => need_flush = true,
                                Err(_) => break,
                            }
                        }
                    }
                }
                w = ws.get_ref().stream.writable(), if need_flush => {
                    if w.is_err() { break; }
                    match ws.flush() {
                        Ok(()) => need_flush = false,
                        Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(_) => break,
                    }
                }
                r = ws.get_ref().stream.readable() => {
                    if r.is_err() { break; }
                    let mut done = false;
                    loop {
                        match ws.read() {
                            Ok(Message::Text(txt)) => {
                                let req: Value = serde_json::from_str(txt.as_str()).unwrap();
                                if req.get("method").is_none() {
                                    state.borrow_mut().responses.push(req);
                                    continue;
                                }
                                let Some(req_id) = req.get("id").cloned() else { continue };
                                state.borrow_mut().requests.push(req.clone());
                                let method = req["method"].as_str().unwrap_or("");
                                let send_msg = |v: Value| { let _ = tx.send(ClientCmd::Send(js::stringify(&v))); };
                                let reply = |res: Value| send_msg(json!({ "id": req_id, "result": res }));

                                let thread = {
                                    let st = state.borrow();
                                    let status = if !st.loaded {
                                        json!({ "type": "notLoaded" })
                                    } else if st.state == "active" {
                                        json!({ "type": st.state, "activeFlags": st.active_flags })
                                    } else {
                                        json!({ "type": st.state })
                                    };
                                    json!({ "id": thread_id, "cwd": cwd, "status": status, "canAcceptDirectInput": true })
                                };

                                match method {
                                    "initialize" => reply(json!({ "userAgent": "codex/0.159.2", "codexHome": cwd })),
                                    "thread/loaded/list" => {
                                        let loaded = state.borrow().loaded;
                                        reply(json!({ "data": if loaded { vec![thread_id.clone()] } else { vec![] }, "nextCursor": null }));
                                    }
                                    "thread/read" => {
                                        reply(json!({ "thread": thread }));
                                        let mut st = state.borrow_mut();
                                        if st.unload_after_read {
                                            st.loaded = false;
                                            st.unload_after_read = false;
                                        }
                                    }
                                    "thread/resume" => {
                                        for k in req["params"].as_object().unwrap().keys() {
                                            assert!(matches!(k.as_str(), "threadId" | "excludeTurns"), "resume must not override live setting: {k}");
                                        }
                                        let (perms, replay_pkt) = {
                                            let mut st = state.borrow_mut();
                                            st.loaded = true;
                                            (st.permissions.clone(), st.replay.clone())
                                        };
                                        let live_status = {
                                            let st = state.borrow();
                                            if st.state == "active" {
                                                json!({ "type": st.state, "activeFlags": st.active_flags })
                                            } else {
                                                json!({ "type": st.state })
                                            }
                                        };
                                        let mut live_thread = thread;
                                        live_thread["status"] = live_status;
                                        reply(json!({
                                            "thread": live_thread,
                                            "approvalPolicy": perms["approvalPolicy"],
                                            "sandbox": perms["sandboxPolicy"]
                                        }));
                                        if let Some(pkt) = replay_pkt {
                                            send_msg(pkt);
                                        }
                                    }
                                    "thread/items/list" => {
                                        let start = req["params"]["cursor"]
                                            .as_str()
                                            .and_then(|s| s.parse::<usize>().ok())
                                            .unwrap_or(0);
                                        let limit = req["params"]["limit"].as_u64().unwrap_or(100) as usize;
                                        let items = state.borrow().items.clone();
                                        let rev: Vec<Value> = items.into_iter().rev().collect();
                                        let end = (start + limit).min(rev.len());
                                        let data: Vec<Value> = rev[start.min(rev.len())..end]
                                            .iter()
                                            .map(|item| json!({ "turnId": turn_id, "item": item }))
                                            .collect();
                                        let next = if start + limit < rev.len() {
                                            json!((start + limit).to_string())
                                        } else {
                                            Value::Null
                                        };
                                        reply(json!({ "data": data, "nextCursor": next }));
                                    }
                                    "thread/queue/list" => {
                                        let q = state.borrow().queue.clone();
                                        reply(json!({ "data": q, "nextCursor": null }));
                                    }
                                    "thread/turns/list" => {
                                        let active = state.borrow().state == "active";
                                        let data = if active {
                                            json!([{ "id": turn_id, "status": "inProgress" }])
                                        } else {
                                            json!([])
                                        };
                                        reply(json!({ "data": data }));
                                    }
                                    "turn/steer" => {
                                        if state.borrow().fail_steer_ended {
                                            state.borrow_mut().state = "idle".into();
                                            state.borrow_mut().fail_steer_ended = false;
                                            send_msg(json!({ "id": req_id, "error": { "code": -32600, "message": "no active turn to steer" } }));
                                        } else {
                                            state.borrow_mut().submissions.push(req);
                                            reply(json!({ "turnId": turn_id }));
                                        }
                                    }
                                    "turn/start" => {
                                        let (loaded, refuse, drop_ack, withhold) = {
                                            let st = state.borrow();
                                            (st.loaded, st.refuse_submission, st.drop_ack, st.withhold_ack)
                                        };
                                        if !loaded {
                                            send_msg(json!({ "id": req_id, "error": { "code": -32600, "message": "Thread is not loaded" } }));
                                        } else if refuse {
                                            send_msg(json!({ "id": req_id, "error": { "code": -32600, "message": "Peer input rejected" } }));
                                        } else {
                                            state.borrow_mut().submissions.push(req);
                                            if drop_ack {
                                                done = true;
                                                break;
                                            }
                                            if !withhold {
                                                reply(json!({ "turn": { "id": turn_id } }));
                                            }
                                        }
                                    }
                                    _ => send_msg(json!({ "id": req_id, "error": { "code": -32601, "message": "Unknown method" } })),
                                }
                            }
                            Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_) | Message::Binary(_)) => {
                                let _ = ws.flush();
                            }
                            Ok(Message::Close(_)) => {
                                done = true;
                                break;
                            }
                            Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => break,
                            Err(_) => {
                                done = true;
                                break;
                            }
                        }
                    }
                    if done { break; }
                }
            }
        }
    }

    #[test]
    fn missing_or_stale_app_server_socket_falls_back_to_desktop_target() {
        run(async {
            let root = temporary("codex-stale-");
            let root_str = text(root.path());
            let dir = format!("{root_str}/app-server-control");
            make_dir(&dir);
            let ipc_path = format!("{root_str}/ipc.sock");
            let thread_id = random_uuid();
            assert_eq!(
                discover_target(&root_str, &ipc_path, &thread_id, Platform::CURRENT).await.unwrap(),
                Target::desktop(&ipc_path)
            );

            // Create a stale socket file with no live listener (bind + drop without unlink).
            let path = format!("{dir}/app-server-control.sock");
            let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            drop(listener);
            let failure = AppServer::new(&path, Some(&thread_id), None, None, Platform::CURRENT)
                .unwrap()
                .connect_host()
                .await
                .unwrap_err();
            assert_eq!(failure.code(), Some("ECONNREFUSED"));
            assert!(failure.to_string().starts_with("App-server connection failed: "), "{failure}");
            assert_eq!(
                discover_target(&root_str, &ipc_path, &thread_id, Platform::CURRENT).await.unwrap(),
                Target::desktop(&ipc_path)
            );
        });
    }

    #[test]
    fn a_refused_handshake_fails_a_reply_in_parts_arrives_and_an_end_after_a_request_is_an_unknown_delivery() {
        async fn next(ws: &mut WebSocket<AsyncUnixIo>) -> Message {
            loop {
                ws.get_ref().stream.readable().await.unwrap();
                match ws.read() {
                    Err(WsError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                    message => return message.unwrap(),
                }
            }
        }
        run(async {
            let root = temporary("codex-parts-");
            let path = format!("{}/app.sock", text(root.path()));
            let listener = UnixListener::bind(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            spawn_local(async move {
                let (mut refused, _) = listener.accept().await.unwrap();
                refused.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = accept_ws_unix(stream, AsyncUnixIo::new, WebSocketConfig::default()).await.unwrap();
                let request: Value = serde_json::from_str(next(&mut ws).await.to_text().unwrap()).unwrap();
                let reply = json!({ "id": request["id"], "result": {} }).to_string();
                let (start, end) = reply.as_bytes().split_at(9);
                let parts = [&[0x01, 9][..], start, &[0x89, 1, b'p'], &[0x80, end.len() as u8], end].concat();
                ws.get_mut().stream.write_all(&parts).await.unwrap();
                let answers = [next(&mut ws).await, next(&mut ws).await];
                assert!(answers.contains(&Message::Pong("p".into())), "{answers:?}");
                next(&mut ws).await;
            });
            let client = || AppServer::new(&path, None, None, None, Platform::CURRENT).unwrap();
            let error = client().connect_host().await.unwrap_err();
            assert!(error.to_string().ends_with("failed: Expected 101 status code"), "{error}");
            let client = client();
            client.connect_host().await.unwrap();
            let error = client.request("turn/start", json!({}).into()).await.unwrap_err();
            assert_eq!(error.to_string(), "App-server disconnected; delivery may be unknown");
        });
    }

    #[test]
    fn loaded_thread_discovery_initializes_host_without_per_thread_read() {
        run(async {
            let srv = FakeAppServer::start().await;
            assert_eq!(
                loaded_app_server_threads(&srv.path, Platform::CURRENT).await.unwrap(),
                HashSet::from([srv.thread_id.clone()])
            );
            let methods: Vec<String> =
                srv.state.borrow().requests.iter().map(|r| r["method"].as_str().unwrap().to_owned()).collect();
            assert_eq!(methods, ["initialize", "thread/loaded/list"]);
            assert_eq!(srv.state.borrow().requests[1]["params"], json!({}));
            srv.set_loaded(false);
            assert!(loaded_app_server_threads(&srv.path, Platform::CURRENT).await.unwrap().is_empty());
            srv.close();
        });
    }

    #[test]
    fn peer_input_authority_unloaded_refusal_and_phone_steer_retry() {
        run(async {
            let srv = FakeAppServer::start().await;
            for st in ["idle", "active"] {
                srv.set_state(st, vec![]);
                let input_id = random_uuid();
                let header = peer_header(&random_uuid(), Some(&"asb-general-support".into()), Some(&input_id));
                let body = format!("{header}\npeer update");
                let res = with_app_server(
                    &srv.path,
                    &srv.thread_id,
                    |c| {
                        let body = body.clone();
                        let input_id = input_id.clone();
                        async move { c.submit(&input_id, &body, false).await }
                    },
                    None,
                    Platform::CURRENT,
                )
                .await
                .unwrap();
                assert_eq!(res, Delivered { status: "accepted".into(), turn_id: Some(srv.turn_id.clone()) });
                assert_eq!(
                    srv.state.borrow().submissions.last().unwrap()["params"],
                    json!({
                        "threadId": srv.thread_id,
                        "input": [],
                        "toolOutput": { "name": "peer_message", "namespace": "asb_bridge", "output": body }
                    })
                );
            }

            // Phone steer when active turn ends right before steer -> retries as turn/start!
            srv.set_state("active", vec![]);
            srv.state.borrow_mut().fail_steer_ended = true;
            let phone_id = random_uuid();
            let phone_res = with_app_server(
                &srv.path,
                &srv.thread_id,
                |c| {
                    let phone_id = phone_id.clone();
                    async move { c.submit(&phone_id, "from phone", true).await }
                },
                None,
                Platform::CURRENT,
            )
            .await
            .unwrap();
            assert_eq!(phone_res, Delivered { status: "accepted".into(), turn_id: Some(srv.turn_id.clone()) });
            assert_eq!(
                srv.state.borrow().submissions.last().unwrap()["params"],
                json!({
                    "threadId": srv.thread_id,
                    "input": [{ "type": "text", "text": "from phone", "text_elements": [] }],
                    "clientUserMessageId": phone_id
                })
            );

            // Lost acknowledgement does not resend.
            srv.state.borrow_mut().drop_ack = true;
            let before = srv.state.borrow().submissions.len();
            assert!(
                with_app_server(
                    &srv.path,
                    &srv.thread_id,
                    |c| async move { c.submit(&random_uuid(), "uncertain", false).await },
                    None,
                    Platform::CURRENT,
                )
                .await
                .is_err()
            );
            assert_eq!(srv.state.borrow().submissions.len(), before + 1);
            srv.state.borrow_mut().drop_ack = false;

            // Unloaded after preflight refuses without loading again.
            srv.state.borrow_mut().submissions.clear();
            srv.state.borrow_mut().unload_after_read = true;
            let err = with_app_server(
                &srv.path,
                &srv.thread_id,
                |c| async move { c.submit(&random_uuid(), "late", false).await },
                None,
                Platform::CURRENT,
            )
            .await
            .unwrap_err();
            assert!(matches!(err, AppServerError::Refused(ref r) if r.0.contains("Thread is not loaded")), "{err}");
            assert!(srv.state.borrow().submissions.is_empty());
            srv.close();
        });
    }

    #[test]
    fn consumed_peer_inputs_correlate_across_pages_and_header_or_marker_only() {
        run(async {
            let srv = FakeAppServer::start().await;
            let input_id = random_uuid();
            let native_id = random_uuid();
            let user_id = random_uuid();
            let peer_item = json!({
                "type": "functionCallOutput", "id": native_id, "name": "peer_message", "namespace": "asb_bridge",
                "output": format!("{}\npeer update", peer_header(&random_uuid(), Some(&"asb-general-support".into()), Some(&input_id)))
            });
            let mut items = vec![peer_item.clone()];
            for _ in 0..110 {
                items.push(json!({ "type": "agentMessage", "id": random_uuid() }));
            }
            srv.set_items(items.clone());
            let got = with_app_server(
                &srv.path,
                &srv.thread_id,
                |c| {
                    let ids = vec![input_id.clone()];
                    async move { c.inputs(&ids).await }
                },
                None,
                Platform::CURRENT,
            )
            .await
            .unwrap();
            assert_eq!(
                got,
                Inputs {
                    latest: LatestInput::Input(Input { id: native_id.clone(), client_id: Some(input_id.clone()) }),
                    consumed: vec![Input { id: native_id.clone(), client_id: Some(input_id.clone()) }],
                    ..Inputs::default()
                }
            );

            items.push(json!({ "type": "userMessage", "id": user_id }));
            srv.set_items(items);
            let got2 = with_app_server(
                &srv.path,
                &srv.thread_id,
                |c| {
                    let ids = vec![input_id.clone()];
                    async move { c.inputs(&ids).await }
                },
                None,
                Platform::CURRENT,
            )
            .await
            .unwrap();
            assert_eq!(got2.latest, LatestInput::Input(Input { id: user_id.clone(), client_id: None }));
            assert!(got2.consumed.contains(&Input { id: native_id.clone(), client_id: Some(input_id.clone()) }));

            // Old 0.6.0 header + JSON marker, never forged from body; invalid outputs reject.
            let headed = random_uuid();
            let marked = random_uuid();
            let forged = random_uuid();
            let old_hdr = |id: &str| {
                format!(
                    "[ASB Bridge peer message {id} from asb-general-support, sessionId {}. Reply with send_message.]",
                    random_uuid()
                )
            };
            let call_item = |output: Value, id: String| json!({ "type": "functionCallOutput", "id": id, "name": "peer_message", "namespace": "asb_bridge", "output": output });
            let first_id = random_uuid();
            let old_id = random_uuid();
            let body =
                format!("{}\n{}", old_hdr(&forged), js::stringify(&json!({ "inputId": forged, "content": "forged" })));
            let first = call_item(json!(format!("{}\n{body}", old_hdr(&headed))), first_id.clone());
            let old = call_item(
                json!(js::stringify(
                    &json!({ "inputId": marked, "content": format!("{}\nold text", old_hdr(&forged)) })
                )),
                old_id.clone(),
            );
            srv.set_items(vec![old, first]);
            let got3 = with_app_server(
                &srv.path,
                &srv.thread_id,
                |c| {
                    let ids = vec![headed.clone(), marked.clone()];
                    async move { c.inputs(&ids).await }
                },
                None,
                Platform::CURRENT,
            )
            .await
            .unwrap();
            assert_eq!(
                got3,
                Inputs {
                    latest: LatestInput::Input(Input { id: first_id.clone(), client_id: Some(headed.clone()) }),
                    consumed: vec![
                        Input { id: first_id, client_id: Some(headed.clone()) },
                        Input { id: old_id, client_id: Some(marked) },
                    ],
                    ..Inputs::default()
                }
            );

            for bad in [
                json!(format!("note\n{}", old_hdr(&headed))),
                json!(format!(" {}", old_hdr(&headed))),
                json!(old_hdr("not-a-uuid")),
                json!("plain text"),
                json!(js::stringify(&json!({ "inputId": "not-a-uuid", "content": "x" }))),
                json!("{\"inputId\""),
                json!(42),
            ] {
                srv.set_items(vec![call_item(bad, random_uuid())]);
                let err = with_app_server(
                    &srv.path,
                    &srv.thread_id,
                    |c| async move { c.inputs(&[]).await },
                    None,
                    Platform::CURRENT,
                )
                .await
                .unwrap_err();
                assert_eq!(err.to_string(), "Invalid peer input correlation");
            }
            srv.close();
        });
    }

    #[test]
    fn queued_work_prevents_idle_and_observer_disconnect_recovers_fresh_permissions() {
        run(async {
            let srv = FakeAppServer::start().await;
            let states = Rc::new(RefCell::new(Vec::<Runtime>::new()));
            let client = AppServer::new(&srv.path, Some(&srv.thread_id), None, None, Platform::CURRENT).unwrap();
            client.connect().await.unwrap();
            srv.set_permissions(json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "dangerFullAccess" } }));
            let _ = client.runtime().await.unwrap();
            client
                .observe(
                    Rc::new({
                        let s = Rc::clone(&states);
                        move |rt| {
                            s.borrow_mut().push(rt);
                            Ok(())
                        }
                    }),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(states.borrow().last(), Some(&Runtime::with_approval("idle", "bypass", false)));

            srv.set_permissions(
                json!({ "approvalPolicy": "on-request", "sandboxPolicy": { "type": "workspaceWrite" } }),
            );
            until(|| (states.borrow().last().map(|s| s.mode.as_str()) == Some("prompting")).then_some(())).await;
            srv.set_queue(vec![json!({ "id": random_uuid() })]);
            srv.request_approval();
            until(|| (states.borrow().last().map(|s| s.status.as_str()) == Some("busy")).then_some(())).await;
            srv.set_permissions(json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "dangerFullAccess" } }));
            until(|| (states.borrow().last().map(|s| s.mode.as_str()) == Some("bypass")).then_some(())).await;
            srv.set_queue(vec![]);
            until(|| (states.borrow().last().map(|s| s.status.as_str()) == Some("idle")).then_some(())).await;
            assert!(srv.state.borrow().responses.is_empty());
            assert!(srv.state.borrow().submissions.is_empty());
            client.close();

            // Disconnect suspends reception (reports unknown) and reconnects with fresh permissions.
            let w_states = Rc::new(RefCell::new(Vec::<Runtime>::new()));
            let disconnected = Rc::new(Cell::new(false));
            let stop = watch_codex(
                &Target::app_server(&srv.path),
                &srv.thread_id,
                Rc::new({
                    let s = Rc::clone(&w_states);
                    move |rt| {
                        s.borrow_mut().push(rt);
                        Ok(())
                    }
                }),
                Rc::new({
                    let d = Rc::clone(&disconnected);
                    move || d.set(true)
                }),
                None,
            )
            .await
            .unwrap();
            srv.disconnect_clients();
            srv.set_permissions(
                json!({ "approvalPolicy": "on-request", "sandboxPolicy": { "type": "workspaceWrite" } }),
            );
            until(|| (w_states.borrow().last().map(|s| s.mode.as_str()) == Some("prompting")).then_some(())).await;
            assert!(!disconnected.get());
            assert!(w_states.borrow().contains(&Runtime::new("unknown", "unknown")));
            stop();
            srv.close();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn codex_watcher_maps_replayed_question_and_stops_polling_on_all_close_reasons() {
        run(async {
            let req_id = "a".repeat(32);
            let available = json!({
                "id": "option", "header": "Select", "question": "Pick?", "isOther": false, "isSecret": false,
                "options": [{ "label": "A, B", "description": "First choice" }]
            });
            let free_text = json!({
                "id": "__proto__", "header": "Select", "question": "Pick?", "isOther": true, "isSecret": false,
                "options": [{ "label": "C", "description": "" }]
            });
            let indexed_q = json!({
                "id": "0", "header": "Idx", "question": "Zero?", "isOther": false, "isSecret": false,
                "options": [{ "label": "Z", "description": "" }]
            });
            let question_pkt = |tid: &str, qid: Value, questions: Value| {
                json!({
                    "id": qid, "method": "item/tool/requestUserInput",
                    "params": { "threadId": tid, "itemId": "different-id", "turnId": "turn-id", "questions": questions, "isBlocking": true, "autoResolutionMs": null }
                })
            };
            let answered = json!({
                "state": "answered",
                "answers": { "Pick?": "Other, text" },
                "answerItems": [{ "selected": ["A, B"] }, { "selected": [], "other": "Other, text" }, { "selected": ["Z"] }]
            });

            // 1. Replayed question maps card, replies once with JS key order (array index "0" first, "__proto__" kept).
            let srv = FakeAppServer::start().await;
            let run_dir = format!("{}/run", srv.root);
            make_dir(&run_dir);
            let req_id_clone = req_id.clone();
            let ans_clone = answered.clone();
            let engine = fake_engine(&run_dir, move |call| {
                if call.route == "/api/agent/wait" {
                    Reply::Json(json!({ "wait": true, "requestId": req_id_clone }))
                } else {
                    Reply::Json(ans_clone.clone())
                }
            })
            .await;
            let pkt = question_pkt(&srv.thread_id, json!(0), json!([available, free_text, indexed_q]));
            srv.state.borrow_mut().replay = Some(pkt.clone());
            let test_env = env(&[("XDG_RUNTIME_DIR", &run_dir)]);
            let stop = watch_codex(
                &Target::app_server(&srv.path),
                &srv.thread_id,
                Rc::new(|_| Ok(())),
                Rc::new(|| {}),
                Some(test_env),
            )
            .await
            .unwrap();
            until(|| (srv.state.borrow().responses.len() == 1).then_some(())).await;
            // Repeat before/after resolved, foreign thread, invalid options, secret question -> ignored.
            srv.send(&pkt);
            srv.send(
                &json!({ "method": "serverRequest/resolved", "params": { "threadId": srv.thread_id, "requestId": 0 } }),
            );
            srv.send(&pkt);
            srv.send(&question_pkt(&random_uuid(), json!(1), json!([available])));
            let mut bad_opt = available.clone();
            bad_opt["options"] = Value::Null;
            srv.send(&question_pkt(&srv.thread_id, json!(2), json!([bad_opt])));
            let mut secret = free_text.clone();
            secret["isSecret"] = json!(true);
            srv.send(&question_pkt(&srv.thread_id, json!(3), json!([available, secret])));
            pause(40).await;
            assert_eq!(engine.calls.borrow().len(), 2);
            let raw_resp = js::stringify(&srv.state.borrow().responses[0]);
            assert_eq!(
                raw_resp,
                "{\"id\":0,\"result\":{\"answers\":{\"0\":{\"answers\":[\"Z\"]},\"option\":{\"answers\":[\"A, B\"]},\"__proto__\":{\"answers\":[\"Other, text\"]}}}}"
            );
            stop();
            drop(engine);
            srv.close();

            // 2. Stops polling with no reply on resolved, thread close, disconnect, and receiver close.
            for close_by in ["resolved", "thread close", "disconnect", "receiver close"] {
                let srv = FakeAppServer::start().await;
                let run_dir = format!("{}/run", srv.root);
                make_dir(&run_dir);
                let req_id_c = req_id.clone();
                let engine = fake_engine(&run_dir, move |call| {
                    if call.route == "/api/agent/wait" {
                        Reply::Json(json!({ "wait": true, "requestId": req_id_c }))
                    } else {
                        Reply::Never
                    }
                })
                .await;
                let client = AppServer::new(&srv.path, Some(&srv.thread_id), None, None, Platform::CURRENT).unwrap();
                client.connect().await.unwrap();
                let sig_slot: Rc<RefCell<Option<AbortSignal>>> = Rc::new(RefCell::new(None));
                let wait_fn: WaitForQuestion = Rc::new({
                    let run_dir = run_dir.clone();
                    let tid = srv.thread_id.clone();
                    let sig_slot = Rc::clone(&sig_slot);
                    move |questions, signal| {
                        sig_slot.replace(Some(signal.clone()));
                        let run_dir = run_dir.clone();
                        let tid = tid.clone();
                        Box::pin(async move {
                            let test_env = env(&[("XDG_RUNTIME_DIR", &run_dir)]);
                            let rt = engine_runtime(&test_env, asb_core::platform::Platform::Linux);
                            wait_for_question(rt.as_ref(), "codex", &tid, questions, &signal).await
                        })
                    }
                });
                client.observe(Rc::new(|_| Ok(())), Some(wait_fn)).await.unwrap();
                let pkt = question_pkt(&srv.thread_id, json!("pending"), json!([available, free_text]));
                srv.send(&pkt);
                srv.send(&pkt);
                until(|| (engine.calls.borrow().len() == 2).then_some(())).await;
                match close_by {
                    "resolved" => {
                        srv.send(&json!({ "method": "serverRequest/resolved", "params": { "threadId": srv.thread_id, "requestId": "unrelated" } }));
                        let _ = client
                            .request("thread/read", asb_core::js::Lossless::from(json!({ "threadId": srv.thread_id })))
                            .await
                            .unwrap();
                        assert!(!sig_slot.borrow().as_ref().unwrap().is_aborted());
                        srv.send(&json!({ "method": "serverRequest/resolved", "params": { "threadId": srv.thread_id, "requestId": "pending" } }));
                    }
                    "thread close" => {
                        srv.send(&json!({ "method": "thread/closed", "params": { "threadId": srv.thread_id } }));
                    }
                    "disconnect" => srv.disconnect_clients(),
                    _ => client.close(),
                }
                until(|| sig_slot.borrow().as_ref().is_some_and(AbortSignal::is_aborted).then_some(())).await;
                pause(30).await;
                assert_eq!(engine.calls.borrow().len(), 2, "close_by={close_by}");
                assert!(srv.state.borrow().responses.is_empty(), "close_by={close_by}");
                client.close();
                drop(engine);
                srv.close();
            }
        });
    }

    #[test]
    fn real_codex_bridge_protocol_refusal_unknown_and_waits_over_app_server() {
        run(async {
            let srv = FakeAppServer::start().await;
            let root = temporary("codex-bridge-as-");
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
            let bridge = Bridge::open_codex(
                &srv.thread_id,
                &config_dir,
                &state_dir,
                &format!("{root_str}/u.sock"),
                Some(test_env),
                Some(200),
            )
            .unwrap();
            bridge.set_target(&Target::app_server(&srv.path)).unwrap();
            let gen0 = bridge.begin_session(None).unwrap().unwrap();
            bridge.start(&sock_dir, &root_str, Some(&gen0)).await.unwrap();

            // 1. waits.test.ts:21 with real watch_codex on app-server!
            let stop = watch_codex(
                &Target::app_server(&srv.path),
                &srv.thread_id,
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
                None,
            )
            .await
            .unwrap();
            let db = Connection::open(format!("{state_dir}/{}.sqlite", srv.thread_id)).unwrap();
            srv.set_state("active", vec!["waitingOnApproval"]);
            until(|| {
                let a: i64 = db.query_row("SELECT approvals FROM runtime WHERE singleton=1", [], |r| r.get(0)).unwrap();
                (a == 1).then_some(())
            })
            .await;
            srv.set_state("idle", vec![]);
            until(|| {
                let a: i64 = db.query_row("SELECT approvals FROM runtime WHERE singleton=1", [], |r| r.get(0)).unwrap();
                (a == 0).then_some(())
            })
            .await;

            // 2. protocol.test.ts:368: app-server refusal clears unread input, sends dropped receipt, permits idle notice.
            let addr = bridge.status().unwrap().to_value()["replyAddress"].as_str().unwrap().to_owned();
            srv.set_state("active", vec![]);
            until(|| (bridge.status().unwrap().to_value()["runtime"]["status"] == "busy").then_some(())).await;
            srv.state.borrow_mut().refuse_submission = true;
            let ref_id = random_uuid();
            let sub_id = random_uuid();
            for frame in [
                json!({ "msgV": 1, "type": "control", "action": "notify_when_idle", "msg_id": sub_id, "from": peer_inbox.address }),
                json!({ "msgV": 1, "type": "user", "msg_id": ref_id, "from": peer_inbox.address, "session_id": srv.thread_id,
                    "message": { "role": "user", "content": "<cross-session-message from-mode=\"prompting\">\nrefuse\n</cross-session-message>" } }),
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
                        f.kind == FrameKind::MessageStatus && f.text("orig_msg_id").as_deref() == Some(ref_id.as_str())
                    })
                    .then_some(())
            })
            .await;
            assert_eq!(bridge.status().unwrap().to_value()["unreadCount"], 0);
            srv.set_state("idle", vec![]);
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

            // 3. protocol.test.ts:397: app-server timeout / drop preserves unknown input and blocks idle notices.
            srv.state.borrow_mut().refuse_submission = false;
            srv.state.borrow_mut().withhold_ack = true;
            let unk_id = random_uuid();
            let mut s = UnixStream::connect(socket_path(&addr).unwrap()).await.unwrap();
            s.write_all(
                (js::stringify(&json!({
                    "msgV": 1, "type": "user", "msg_id": unk_id, "from": peer_inbox.address, "session_id": srv.thread_id,
                    "message": { "role": "user", "content": "<cross-session-message from-mode=\"prompting\">\ntimeout\n</cross-session-message>" }
                })) + "\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
            s.shutdown().await.unwrap();
            until(|| {
                let st: Option<String> =
                    db.query_row("SELECT status FROM messages WHERE id=?", [&unk_id], |r| r.get(0)).ok();
                (st.as_deref() == Some("unknown")).then_some(())
            })
            .await;
            assert_eq!(bridge.status().unwrap().to_value()["unreadCount"], 1);

            // 4. protocol.test.ts:125 (app-server path): peer header with inputId + consumption reduces unreadCount.
            srv.state.borrow_mut().withhold_ack = false;
            srv.set_state("idle", vec![]);
            let peer_path = socket_path(&peer_inbox.address).unwrap();
            write(
                &format!("{config_dir}/sessions/{peer_pid}.json"),
                &json!({
                    "pid": peer_pid, "sessionId": peer_id, "name": "asb-general-support",
                    "messagingSocketPath": peer_path, "cwd": root_str, "peerProtocol": 1,
                    "peerFeatures": ["notify_idle"], "procStart": peer_start
                }),
            );
            let hdr_id = random_uuid();
            let before_subs = srv.state.borrow().submissions.len();
            let mut s = UnixStream::connect(socket_path(&addr).unwrap()).await.unwrap();
            s.write_all(
                (js::stringify(&json!({
                    "msgV": 1, "type": "user", "msg_id": hdr_id, "from": peer_inbox.address, "session_id": srv.thread_id,
                    "message": { "role": "user", "content": format!("<cross-session-message from=\"{}\" from-mode=\"prompting\">\nhello app-server\n</cross-session-message>", peer_inbox.address) }
                })) + "\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
            s.shutdown().await.unwrap();
            until(|| (srv.state.borrow().submissions.len() == before_subs + 1).then_some(())).await;
            let delivered_text = srv.state.borrow().submissions.last().unwrap()["params"]["toolOutput"]["output"]
                .as_str()
                .unwrap()
                .to_owned();
            let input_id: String =
                db.query_row("SELECT desktop_input_id FROM messages WHERE id=?", [&hdr_id], |r| r.get(0)).unwrap();
            assert_eq!(
                delivered_text,
                format!("Peer message {input_id} from asb-general-support, sessionId {peer_id}\nhello app-server")
            );
            assert!(delivered_text.len() - "\nhello app-server".len() <= 178);
            let unread_before = bridge.status().unwrap().to_value()["unreadCount"].as_u64().unwrap();
            srv.set_items(vec![json!({
                "type": "functionCallOutput", "id": random_uuid(), "name": "peer_message",
                "namespace": "asb_bridge", "output": delivered_text
            })]);
            bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap();
            until(|| {
                (bridge.status().unwrap().to_value()["unreadCount"].as_u64().unwrap() == unread_before - 1)
                    .then_some(())
            })
            .await;

            // 5. fail() rejects only waiting requests; a later request waits for its own timeout.
            let c2 = AppServer::new(&srv.path, Some(&srv.thread_id), None, Some(120), Platform::CURRENT).unwrap();
            c2.connect().await.unwrap();
            c2.close();
            pause(20).await;
            let late_err = c2
                .request("thread/read", asb_core::js::Lossless::from(json!({ "threadId": srv.thread_id })))
                .await
                .unwrap_err();
            assert_eq!(late_err.to_string(), "App-server request timed out; delivery may be unknown");

            stop();
            bridge.close().await.unwrap();
            peer_inbox.close().await.unwrap();
            srv.close();
        });
    }

    #[test]
    fn p8_app_server_rejects_message_over_128_mib_and_p3_p11_and_zod_infinity() {
        use base64::Engine as _;
        use sha1::{Digest as _, Sha1};
        use std::os::unix::fs::PermissionsExt as _;
        use tokio::io::AsyncReadExt as _;
        use tokio::net::UnixListener;

        // Note 2: zod reports Infinity and -Infinity for non-number schemas too.
        let inf_err = asb_bridge::zod::text().parse(Some(&asb_core::js::Lossless::Number(f64::INFINITY))).unwrap_err();
        assert!(inf_err.to_string().contains("expected string, received Infinity"), "got: {inf_err}");
        let neg_inf_err =
            asb_bridge::zod::text().parse(Some(&asb_core::js::Lossless::Number(f64::NEG_INFINITY))).unwrap_err();
        assert!(neg_inf_err.to_string().contains("expected string, received -Infinity"), "got: {neg_inf_err}");

        run(async {
            // 1. P8: WebSocket frame header claiming 128 MiB + 1 byte immediately disconnects.
            {
                let root = temporary("p8-huge-");
                let sock_path = format!("{}/app.sock", text(root.path()));
                let listener = UnixListener::bind(&sock_path).unwrap();
                fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).unwrap();

                let server = spawn_local(async move {
                    let (mut s, _) = listener.accept().await.unwrap();
                    let mut req_buf = vec![0u8; 4096];
                    let n = s.read(&mut req_buf).await.unwrap();
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let key = req
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("Sec-WebSocket-Key:").or_else(|| l.strip_prefix("sec-websocket-key:"))
                        })
                        .unwrap()
                        .trim();
                    let mut sha = Sha1::new();
                    sha.update(key.as_bytes());
                    sha.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
                    let accept = base64::engine::general_purpose::STANDARD.encode(sha.finalize());
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                    );
                    s.write_all(resp.as_bytes()).await.unwrap();

                    // Send a single unmasked server text frame header claiming 134,217,729 bytes (128 MiB + 1).
                    let mut hdr = [0u8; 10];
                    hdr[0] = 0x81; // FIN + text opcode
                    hdr[1] = 127; // 64-bit extended length
                    hdr[2..10].copy_from_slice(&134_217_729u64.to_be_bytes());
                    let _ = s.write_all(&hdr).await;
                    let _ = s.flush().await;
                    // Keep socket open briefly so client must disconnect on size limit, not EOF.
                    pause(500).await;
                });

                let client =
                    AppServer::new(&sock_path, Some(&random_uuid()), None, Some(1_000), Platform::CURRENT).unwrap();
                let err = client.connect().await.unwrap_err();
                assert_eq!(err.to_string(), "App-server disconnected; delivery may be unknown");
                server.abort();
            }

            // 2. P3: spaces in path fail connect (falling back to desktop in discover_target); `#` fails with fragment error.
            {
                let root = temporary("p3-url-");
                let space_dir = format!("{}/with space/app-server-control", text(root.path()));
                make_dir(&format!("{}/with space", text(root.path())));
                make_dir(&space_dir);
                let space_sock = format!("{space_dir}/app-server-control.sock");
                let _l1 = UnixListener::bind(&space_sock).unwrap();
                fs::set_permissions(&space_sock, fs::Permissions::from_mode(0o600)).unwrap();
                let tid = random_uuid();
                let fallback = asb_bridge::codex::discover_target(
                    &format!("{}/with space", text(root.path())),
                    "/tmp/desk.sock",
                    &tid,
                    Platform::CURRENT,
                )
                .await
                .unwrap();
                assert_eq!(fallback, Target::desktop("/tmp/desk.sock"));

                let hash_dir = format!("{}/with#hash/app-server-control", text(root.path()));
                make_dir(&format!("{}/with#hash", text(root.path())));
                make_dir(&hash_dir);
                let hash_sock = format!("{hash_dir}/app-server-control.sock");
                let _l2 = UnixListener::bind(&hash_sock).unwrap();
                fs::set_permissions(&hash_sock, fs::Permissions::from_mode(0o600)).unwrap();
                let frag_err = asb_bridge::codex::discover_target(
                    &format!("{}/with#hash", text(root.path())),
                    "/tmp/desk.sock",
                    &tid,
                    Platform::CURRENT,
                )
                .await
                .unwrap_err();
                assert!(frag_err.to_string().starts_with("URL has fragment component ws+unix://"), "got: {frag_err}");
            }

            // 3. P11: close() during a slow HTTP 101 handshake aborts connect immediately and sends no initialize.
            {
                let root = temporary("p11-stop-");
                let sock_path = format!("{}/app.sock", text(root.path()));
                let listener = UnixListener::bind(&sock_path).unwrap();
                fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).unwrap();
                let saw_init = Rc::new(Cell::new(false));
                let saw_init_s = Rc::clone(&saw_init);
                let server = spawn_local(async move {
                    let (mut s, _) = listener.accept().await.unwrap();
                    let mut req_buf = vec![0u8; 4096];
                    let _ = s.read(&mut req_buf).await;
                    pause(150).await;
                    let mut extra = vec![0u8; 256];
                    if matches!(s.read(&mut extra).await, Ok(n) if n > 0) {
                        saw_init_s.set(true);
                    }
                });

                let client =
                    AppServer::new(&sock_path, Some(&random_uuid()), None, Some(2_000), Platform::CURRENT).unwrap();
                let c_close = client.clone();
                spawn_local(async move {
                    pause(30).await;
                    c_close.close();
                });
                let t0 = std::time::Instant::now();
                let err = client.connect().await.unwrap_err();
                assert!(
                    t0.elapsed() < std::time::Duration::from_millis(500),
                    "P11: close did not stop handshake: {:?}",
                    t0.elapsed()
                );
                assert!(err.is_disconnected(), "expected disconnected error, got: {err}");
                server.await.unwrap();
                assert!(!saw_init.get(), "P11: must not send initialize after close");
            }
        });
    }

    #[test]
    fn app_server_approval_requests_send_accept_amendment_session_and_decline() {
        use std::collections::VecDeque;

        use asb_bridge::app_server::WaitForApproval;
        use asb_bridge::approval::Decision;

        run(async {
            let srv = FakeAppServer::start().await;
            let client = AppServer::new(&srv.path, Some(&srv.thread_id), None, None, Platform::CURRENT).unwrap();
            client.connect().await.unwrap();

            let decisions = Rc::new(RefCell::new(VecDeque::from([
                Some(Decision::Allow),
                Some(Decision::AllowAlways),
                Some(Decision::AllowAlways),
                Some(Decision::Deny { note: None }),
                Some(Decision::Allow),
                Some(Decision::AllowAlways),
                Some(Decision::Deny { note: Some(asb_core::js::Units::from("no")) }),
            ])));
            let seen_cards: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
            let d_ref = Rc::clone(&decisions);
            let c_ref = Rc::clone(&seen_cards);
            let wait_a: WaitForApproval = Rc::new(move |card, _signal| {
                c_ref.borrow_mut().push(serde_json::from_str(&js::stringify_lossless(&card)).unwrap());
                let next = d_ref.borrow_mut().pop_front().flatten();
                Box::pin(async move { next })
            });
            client.set_wait_for_approval(Some(wait_a));
            client.observe(Rc::new(|_| Ok(())), None).await.unwrap();

            let requests = vec![
                json!({
                    "id": "cmd-allow",
                    "method": "item/commandExecution/requestApproval",
                    "params": {
                        "threadId": srv.thread_id,
                        "command": "cargo test",
                        "cwd": "/repo",
                        "reason": "Run tests",
                        "proposedExecpolicyAmendment": ["cargo", "test"]
                    }
                }),
                json!({
                    "id": "cmd-always-amend",
                    "method": "item/commandExecution/requestApproval",
                    "params": {
                        "threadId": srv.thread_id,
                        "command": "cargo test",
                        "proposedExecpolicyAmendment": ["cargo", "test"]
                    }
                }),
                json!({
                    "id": "cmd-always-session",
                    "method": "item/commandExecution/requestApproval",
                    "params": {
                        "threadId": srv.thread_id,
                        "command": "rm -rf tmp"
                    }
                }),
                json!({
                    "id": "cmd-decline",
                    "method": "item/commandExecution/requestApproval",
                    "params": { "threadId": srv.thread_id }
                }),
                json!({
                    "id": "file-allow",
                    "method": "item/fileChange/requestApproval",
                    "params": { "threadId": srv.thread_id, "grantRoot": "/repo", "reason": "Edit file" }
                }),
                json!({
                    "id": "file-always",
                    "method": "item/fileChange/requestApproval",
                    "params": { "threadId": srv.thread_id, "grantRoot": "/repo" }
                }),
                json!({
                    "id": "file-decline",
                    "method": "item/fileChange/requestApproval",
                    "params": { "threadId": srv.thread_id }
                }),
            ];

            for req in &requests {
                srv.send(req);
            }
            until(|| (srv.state.borrow().responses.len() == requests.len()).then_some(())).await;

            let responses = srv.state.borrow().responses.clone();
            assert_eq!(
                responses,
                vec![
                    json!({ "id": "cmd-allow", "result": { "decision": "accept" } }),
                    json!({
                        "id": "cmd-always-amend",
                        "result": {
                            "decision": {
                                "acceptWithExecpolicyAmendment": {
                                    "execpolicy_amendment": ["cargo", "test"]
                                }
                            }
                        }
                    }),
                    json!({ "id": "cmd-always-session", "result": { "decision": "acceptForSession" } }),
                    json!({ "id": "cmd-decline", "result": { "decision": "decline" } }),
                    json!({ "id": "file-allow", "result": { "decision": "accept" } }),
                    json!({ "id": "file-always", "result": { "decision": "acceptForSession" } }),
                    json!({ "id": "file-decline", "result": { "decision": "decline" } }),
                ]
            );

            let cards = seen_cards.borrow();
            assert_eq!(cards.len(), requests.len());
            assert_eq!(cards[0]["title"], "Allow a shell command?");
            assert_eq!(cards[0]["allowAlwaysLabel"], "Always allow");
            assert_eq!(
                cards[0]["display"],
                json!([
                    { "label": "Command", "text": "cargo test", "mono": true },
                    { "label": "Folder", "text": "/repo", "mono": true },
                    { "label": "Reason", "text": "Run tests", "mono": false }
                ])
            );
            assert_eq!(cards[3]["display"], json!([{ "label": "Action", "text": "Shell command", "mono": false }]));
            assert_eq!(cards[4]["title"], "Allow file changes?");
            assert_eq!(
                cards[4]["display"],
                json!([
                    { "label": "Folder", "text": "/repo", "mono": true },
                    { "label": "Reason", "text": "Edit file", "mono": false }
                ])
            );
            assert_eq!(cards[6]["display"], json!([{ "label": "Action", "text": "File change", "mono": false }]));

            client.close();
            srv.close();
        });
    }
}
