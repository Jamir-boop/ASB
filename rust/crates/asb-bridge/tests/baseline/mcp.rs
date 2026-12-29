//! Step 3 tests and byte-for-byte recorded oracle for the stdio MCP server (`asb_bridge::mcp`).

use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;
use std::time::{Duration, Instant};

use asb_bridge::bridge::{Bridge, Policy};
use asb_bridge::codex_server::build_codex_tools as build_real_codex_tools;
use asb_bridge::host::{Delivered, Delivery, DeliveryError, Host, Inputs, LatestInput, LocalFuture, Runtime};
use asb_bridge::mcp::{
    CloseReason, MAX_BUFFER_BYTES, McpServer, ServerConfig, ToolResult, ToolSpec, empty_object_validator,
    simple_inbox_policy_schema, status_schema_json,
};
use asb_bridge::zod;
use asb_core::js::{self, Units};
use asb_core::platform::Env;
use asb_core::process::random_uuid;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, duplex};
use tokio::task::spawn_local;

use crate::support::{env, make_dir, pause, run, temporary, text};

struct McpDummyHost {
    submissions: RefCell<Vec<String>>,
}

impl McpDummyHost {
    fn new() -> Rc<Self> {
        Rc::new(Self { submissions: RefCell::new(Vec::new()) })
    }
}

impl Host for McpDummyHost {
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
        asb_bridge::host::CODEX_RECEIVER_ERROR
    }

    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
        Box::pin(async { Ok(Runtime::new("idle", "prompting")) })
    }

    fn inputs(&self, _: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>> {
        Box::pin(async {
            Ok(Inputs { latest: LatestInput::None, consumed: Vec::new(), lost: Vec::new(), withdrawn: Vec::new() })
        })
    }

    fn deliver(&self, delivery: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>> {
        self.submissions.borrow_mut().push(delivery.text.to_string_lossy());
        Box::pin(async { Ok(Delivered { status: "started".into(), turn_id: None }) })
    }
}

/// Builds the 5 Codex MCP tools via the real `asb_bridge::codex_server::build_codex_tools`.
fn build_codex_tools(
    config_dir: String,
    state_dir: String,
    ipc_path: String,
    test_env: Env,
    host: Rc<McpDummyHost>,
    bound_bridge: Rc<RefCell<Option<Bridge>>>,
) -> Vec<ToolSpec> {
    let env_open = test_env.clone();
    let open_bridge = Rc::new({
        let config_dir = config_dir.clone();
        move |id: &str| Bridge::with_env(id, &config_dir, &state_dir, &ipc_path, host.clone(), env_open.clone())
    });
    let start_receiver =
        Rc::new(|_tid: String, _cwd: String| Box::pin(async { Ok(()) }) as LocalFuture<'static, io::Result<()>>);
    build_real_codex_tools(config_dir, test_env, bound_bridge, open_bridge, start_receiver)
}

fn decode_base64(input: &str) -> Vec<u8> {
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let a = val(chunk[0]).unwrap();
        let b = val(chunk[1]).unwrap();
        out.push((a << 2) | (b >> 4));
        if chunk.len() > 2 && chunk[2] != b'=' {
            let c = val(chunk[2]).unwrap();
            out.push((b << 4) | (c >> 2));
            if chunk.len() > 3 && chunk[3] != b'=' {
                let d = val(chunk[3]).unwrap();
                out.push((c << 6) | d);
            }
        }
    }
    out
}

#[test]
fn oracle_recorded_mcp_exchanges_match_byte_for_byte() {
    run(async {
        let fixture: Value =
            serde_json::from_str(include_str!("../fixtures/bridge-mcp.json")).expect("parse bridge-mcp.json");
        let thread_a = fixture["threadA"].as_str().unwrap();
        let peer_a = fixture["peerA"].as_str().unwrap();
        let sessions = fixture["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 19);

        for session in sessions {
            let name = session["name"].as_str().unwrap();
            let root = temporary(&format!("asb-mcp-replay-{name}-"));
            let root_str = text(root.path());
            let config_dir = format!("{root_str}/.claude");
            let state_dir = format!("{root_str}/.codex/plugin-state/asb-bridge");
            let ipc_path = format!("{root_str}/unavailable.sock");
            make_dir(&format!("{config_dir}/sessions"));
            make_dir(&state_dir);

            let test_env = env(&[
                ("HOME", &root_str),
                ("CODEX_HOME", &format!("{root_str}/.codex")),
                ("CLAUDE_CONFIG_DIR", &config_dir),
                ("XDG_STATE_HOME", &format!("{root_str}/xdg-state")),
                ("XDG_RUNTIME_DIR", &format!("{root_str}/xdg-run")),
            ]);

            // Seed session 2's DB identically to make-bridge-mcp.mjs.
            if name == "elicitation_and_framing" {
                let seed_bridge = Bridge::with_env(
                    thread_a,
                    &config_dir,
                    &state_dir,
                    &ipc_path,
                    McpDummyHost::new(),
                    test_env.clone(),
                )
                .unwrap();
                seed_bridge.close().await.unwrap();
                let db = Connection::open(format!("{state_dir}/{thread_a}.sqlite")).unwrap();
                for i in 0..6i64 {
                    db.execute(
                        "INSERT INTO messages (id,peer_id,direction,text,status,created_at) VALUES (?,?,'out','t','unknown',?)",
                        params![format!("m-{i}"), peer_a, i],
                    )
                    .unwrap();
                }
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,created_at) VALUES ('h-1',?,'in','secret','held',100)",
                    [peer_a],
                )
                .unwrap();
            }

            let bound = Rc::new(RefCell::new(None));
            let tools = build_codex_tools(
                config_dir.clone(),
                state_dir.clone(),
                ipc_path.clone(),
                test_env,
                McpDummyHost::new(),
                Rc::clone(&bound),
            );
            // The recorded version, so that a new Bridge version needs no new recording.
            let config = ServerConfig { version: "0.15.8".into(), ..ServerConfig::default() };
            let server = Rc::new(McpServer::new(config, tools));

            let (mut client_to_srv, srv_reader) = duplex(64 * 1024);
            let (srv_writer, client_from_srv) = duplex(64 * 1024);
            let srv_handle = spawn_local({
                let server = Rc::clone(&server);
                async move { server.run(srv_reader, srv_writer).await }
            });
            let mut lines = BufReader::new(client_from_srv).lines();

            for step in session["steps"].as_array().unwrap() {
                let label = step["label"].as_str().unwrap();
                if let Some(writes) = step.get("writes").and_then(Value::as_array) {
                    for chunk in writes {
                        client_to_srv.write_all(chunk.as_str().unwrap().as_bytes()).await.unwrap();
                        client_to_srv.flush().await.unwrap();
                        pause(10).await;
                    }
                } else if let Some(b64) = step.get("sendBase64").and_then(Value::as_str) {
                    client_to_srv.write_all(&decode_base64(b64)).await.unwrap();
                    client_to_srv.flush().await.unwrap();
                } else if let Some(rep) = step.get("sendRepeat") {
                    let prefix = rep["prefix"].as_str().unwrap();
                    let fill = rep["fill"].as_str().unwrap();
                    let count = rep["count"].as_u64().unwrap() as usize;
                    let suffix = rep["suffix"].as_str().unwrap();
                    let mut payload = String::with_capacity(prefix.len() + fill.len() * count + suffix.len());
                    payload.push_str(prefix);
                    for _ in 0..count {
                        payload.push_str(fill);
                    }
                    payload.push_str(suffix);
                    client_to_srv.write_all(payload.as_bytes()).await.unwrap();
                    client_to_srv.flush().await.unwrap();
                } else {
                    let send = step["send"].as_str().unwrap();
                    client_to_srv.write_all(send.as_bytes()).await.unwrap();
                    client_to_srv.flush().await.unwrap();
                }

                let expected: Vec<&str> =
                    step["expectLines"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
                let mut got = Vec::new();
                for _ in 0..expected.len() {
                    let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                        .await
                        .unwrap_or_else(|_| panic!("{name}/{label}: timed out waiting for stdout line"))
                        .unwrap()
                        .unwrap_or_else(|| panic!("{name}/{label}: stdout closed early"));
                    got.push(line);
                }
                if expected.is_empty() {
                    let stray = tokio::time::timeout(Duration::from_millis(40), lines.next_line()).await;
                    assert!(stray.is_err(), "{name}/{label}: unexpected output line: {stray:?}");
                }
                assert_eq!(got, expected, "byte mismatch in {name}/{label}");
            }

            // Some sessions end with an open dialog, and the end of stdin would wait for its 60 s.
            server.close();
            assert_eq!(srv_handle.await.unwrap().unwrap(), CloseReason::Closed);
            let maybe = bound.borrow_mut().take();
            if let Some(b) = maybe {
                b.close().await.unwrap();
            }
        }
    });
}

#[test]
fn mcp_elicitation_timeout_cancels_and_ignores_late_reply() {
    run(async {
        let root = temporary("asb-mcp-timeout-");
        let root_str = text(root.path());
        let config_dir = format!("{root_str}/.claude");
        let state_dir = format!("{root_str}/.codex/plugin-state/asb-bridge");
        let ipc_path = format!("{root_str}/unavailable.sock");
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&state_dir);
        let thread_id = random_uuid();
        let test_env = env(&[
            ("HOME", &root_str),
            ("CODEX_HOME", &format!("{root_str}/.codex")),
            ("CLAUDE_CONFIG_DIR", &config_dir),
            ("XDG_STATE_HOME", &format!("{root_str}/xdg-state")),
            ("XDG_RUNTIME_DIR", &format!("{root_str}/xdg-run")),
        ]);
        let bound = Rc::new(RefCell::new(None));
        let tools =
            build_codex_tools(config_dir, state_dir, ipc_path, test_env, McpDummyHost::new(), Rc::clone(&bound));
        let config = ServerConfig { elicit_timeout: Duration::from_millis(80), ..ServerConfig::default() };
        let server = Rc::new(McpServer::new(config, tools));

        let (mut tx, srv_in) = duplex(16 * 1024);
        let (srv_out, rx) = duplex(16 * 1024);
        let srv_handle = spawn_local({
            let server = Rc::clone(&server);
            async move { server.run(srv_in, srv_out).await }
        });
        let mut lines = BufReader::new(rx).lines();

        // Initialize with form elicitation.
        tx.write_all(
            (js::stringify(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": { "elicitation": { "form": {} } },
                    "clientInfo": { "name": "test", "version": "1.0" }
                }
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let _init = lines.next_line().await.unwrap().unwrap();

        // Call inbox policy and do NOT answer.
        tx.write_all(
            (js::stringify(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "inbox", "arguments": { "view": "policy" }, "_meta": { "threadId": thread_id } }
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let elicit_req = lines.next_line().await.unwrap().unwrap();
        assert!(elicit_req.contains("\"method\":\"elicitation/create\""));
        assert!(elicit_req.ends_with(",\"jsonrpc\":\"2.0\",\"id\":0}"));

        // Concurrent ping succeeds while elicitation is waiting!
        tx.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n").await.unwrap();
        let ping_rep = lines.next_line().await.unwrap().unwrap();
        assert_eq!(ping_rep, "{\"result\":{},\"jsonrpc\":\"2.0\",\"id\":99}");

        // After 80 ms, server sends notifications/cancelled and returns timeout isError tool reply.
        let cancelled = lines.next_line().await.unwrap().unwrap();
        assert_eq!(
            cancelled,
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":0,\"reason\":\"McpError: MCP error -32001: Request timed out\"}}"
        );
        let err_reply = lines.next_line().await.unwrap().unwrap();
        assert_eq!(
            err_reply,
            "{\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"MCP error -32001: Request timed out\"}],\"isError\":true},\"jsonrpc\":\"2.0\",\"id\":2}"
        );

        // Late reply has no effect and policy remains default.
        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"action\":\"accept\",\"content\":{\"policy\":\"hold\"}}}\n",
        )
        .await
        .unwrap();
        tx.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n").await.unwrap();
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "{\"result\":{},\"jsonrpc\":\"2.0\",\"id\":3}");
        assert_eq!(bound.borrow().as_ref().unwrap().policy().unwrap(), Policy::Default);

        // The end of stdin does not end a waiting dialog: it still gets its timeout, and then `run` ends.
        tx.write_all(
            (js::stringify(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "inbox", "arguments": { "view": "policy" }, "_meta": { "threadId": thread_id } }
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        assert!(lines.next_line().await.unwrap().unwrap().contains("\"method\":\"elicitation/create\""));
        drop(tx);
        assert!(lines.next_line().await.unwrap().unwrap().contains("\"method\":\"notifications/cancelled\""));
        assert_eq!(lines.next_line().await.unwrap().unwrap(), err_reply.replace("\"id\":2}", "\"id\":4}"));
        assert_eq!(srv_handle.await.unwrap().unwrap(), CloseReason::Eof);
        let maybe = bound.borrow_mut().take();
        if let Some(b) = maybe {
            b.close().await.unwrap();
        }
    });
}

#[test]
fn mcp_ignores_batches_and_overflow_while_dialog_waits_fires_on_close_once_with_no_reply() {
    run(async {
        // 1. Normal EOF does NOT call on_close (BRC-010); batch array is ignored with no reply.
        let closed_eof = Rc::new(Cell::new(0usize));
        let server_eof = Rc::new(McpServer::new(
            ServerConfig {
                on_close: Some(Rc::new({
                    let f = Rc::clone(&closed_eof);
                    move || f.set(f.get() + 1)
                })),
                ..ServerConfig::default()
            },
            vec![],
        ));
        let (mut tx, srv_in) = duplex(16 * 1024);
        let (srv_out, rx) = duplex(16 * 1024);
        let h = spawn_local({
            let s = Rc::clone(&server_eof);
            async move { s.run(srv_in, srv_out).await }
        });
        tx.write_all(
            b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"},{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"unknown\"}]\n\
              {\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n",
        )
        .await
        .unwrap();
        drop(tx);
        let mut lines = BufReader::new(rx).lines();
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "{\"result\":{},\"jsonrpc\":\"2.0\",\"id\":3}");
        assert!(lines.next_line().await.unwrap().is_none());
        assert_eq!(h.await.unwrap().unwrap(), CloseReason::Eof);
        assert_eq!(closed_eof.get(), 0);

        // 2. Overflow while a dialog is waiting: on_close fires once, dialog fails with no stdout reply, run ends.
        let root = temporary("asb-mcp-overflow-dialog-");
        let root_str = text(root.path());
        let config_dir = format!("{root_str}/.claude");
        let state_dir = format!("{root_str}/.codex/plugin-state/asb-bridge");
        let ipc_path = format!("{root_str}/unavailable.sock");
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&state_dir);
        let thread_id = random_uuid();
        let test_env = env(&[
            ("HOME", &root_str),
            ("CODEX_HOME", &format!("{root_str}/.codex")),
            ("CLAUDE_CONFIG_DIR", &config_dir),
            ("XDG_STATE_HOME", &format!("{root_str}/xdg-state")),
            ("XDG_RUNTIME_DIR", &format!("{root_str}/xdg-run")),
        ]);
        let bound = Rc::new(RefCell::new(None));
        let tools =
            build_codex_tools(config_dir, state_dir, ipc_path, test_env, McpDummyHost::new(), Rc::clone(&bound));
        let closed_ovf = Rc::new(Cell::new(0usize));
        let server_ovf = Rc::new(McpServer::new(
            ServerConfig {
                max_buffer_bytes: MAX_BUFFER_BYTES,
                on_close: Some(Rc::new({
                    let f = Rc::clone(&closed_ovf);
                    move || f.set(f.get() + 1)
                })),
                ..ServerConfig::default()
            },
            tools,
        ));
        let (mut tx, srv_in) = duplex(256 * 1024);
        let (srv_out, rx) = duplex(64 * 1024);
        let h = spawn_local({
            let s = Rc::clone(&server_ovf);
            async move { s.run(srv_in, srv_out).await }
        });
        let mut lines = BufReader::new(rx).lines();
        tx.write_all(
            (js::stringify(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": { "elicitation": {} },
                    "clientInfo": { "name": "test", "version": "1.0" }
                }
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let _init = lines.next_line().await.unwrap().unwrap();
        tx.write_all(
            (js::stringify(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "inbox", "arguments": { "view": "policy" }, "_meta": { "threadId": thread_id } }
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let elicit = lines.next_line().await.unwrap().unwrap();
        assert!(elicit.contains("\"method\":\"elicitation/create\""));

        // Exceed 10 MiB (even with a newline in the overflowing chunk) while the dialog waits.
        let chunk = vec![b'x'; 64 * 1024];
        let mut sent = 0usize;
        while sent <= MAX_BUFFER_BYTES {
            let to_send = if sent + chunk.len() > MAX_BUFFER_BYTES {
                let mut last = vec![b'x'; 64 * 1024];
                last[64 * 1024 - 1] = b'\n';
                last
            } else {
                chunk.clone()
            };
            if tx.write_all(&to_send).await.is_err() {
                break;
            }
            sent += to_send.len();
        }
        let reason = tokio::time::timeout(Duration::from_secs(2), h).await.expect("run must end").unwrap().unwrap();
        assert_eq!(reason, CloseReason::BufferOverflow);
        assert_eq!(closed_ovf.get(), 1);
        // No line emitted on stdout after overflow (waiting dialog error is suppressed).
        assert!(lines.next_line().await.unwrap().is_none());
        // Calling close() again does not invoke on_close a second time.
        server_ovf.close();
        assert_eq!(closed_ovf.get(), 1);
        let maybe = bound.borrow_mut().take();
        if let Some(b) = maybe {
            b.close().await.unwrap();
        }

        // 3. Verify simple_inbox_policy_schema (agy/mcode) has no enumNames and matches expected shape.
        let simple = simple_inbox_policy_schema().to_value();
        assert_eq!(simple["properties"]["policy"]["enum"], json!(["default", "accept", "hold", "refuse"]));
        assert!(simple["properties"]["policy"].get("enumNames").is_none());
        assert!(zod::uuid().parse(Some(&Units::from(random_uuid().as_str()).into())).is_ok());
    });
}

#[test]
fn mcp_close_while_stdin_is_open_and_silent_ends_run_within_one_second() {
    run(async {
        let on_close_count = Rc::new(Cell::new(0usize));
        let server = Rc::new(McpServer::new(
            ServerConfig {
                on_close: Some(Rc::new({
                    let c = Rc::clone(&on_close_count);
                    move || c.set(c.get() + 1)
                })),
                ..ServerConfig::default()
            },
            vec![],
        ));
        let (_keep_stdin_open, srv_in) = duplex(4096);
        let (srv_out, _rx) = duplex(4096);
        let h = spawn_local({
            let s = Rc::clone(&server);
            async move { s.run(srv_in, srv_out).await }
        });
        pause(20).await;
        let started = Instant::now();
        server.close();
        server.close();
        let reason = tokio::time::timeout(Duration::from_secs(1), h)
            .await
            .expect("close() must end run() within 1 s while stdin stays open")
            .unwrap()
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(reason, CloseReason::Closed);
        assert_eq!(on_close_count.get(), 1);
    });
}

#[test]
fn mcp_cancel_while_slow_send_runs_finishes_send_with_no_reply() {
    run(async {
        let completed = Rc::new(Cell::new(false));
        let slow_tool = ToolSpec {
            name: "slow_send",
            description: "Slow send for cancellation test.",
            input_schema_json: status_schema_json(),
            validator: empty_object_validator(),
            annotations: None,
            meta: None,
            handler: Rc::new({
                let completed = Rc::clone(&completed);
                move |_args, _meta, _ctx| {
                    let completed = Rc::clone(&completed);
                    Box::pin(async move {
                        pause(80).await;
                        completed.set(true);
                        Ok(ToolResult::value(json!({ "sent": true })))
                    })
                }
            }),
        };
        let server = Rc::new(McpServer::new(ServerConfig::default(), vec![slow_tool]));
        let (mut tx, srv_in) = duplex(16 * 1024);
        let (srv_out, rx) = duplex(16 * 1024);
        let h = spawn_local({
            let s = Rc::clone(&server);
            async move { s.run(srv_in, srv_out).await }
        });
        let mut lines = BufReader::new(rx).lines();

        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"tools/call\",\"params\":{\"name\":\"slow_send\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();
        pause(15).await;
        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":42,\"reason\":\"user\"}}\n",
        )
        .await
        .unwrap();
        pause(120).await;
        assert!(completed.get(), "cancelled tool call must still run to completion");

        // Follow-up ping confirms the cancelled call emitted no reply ahead of it.
        tx.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":43,\"method\":\"ping\"}\n").await.unwrap();
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "{\"result\":{},\"jsonrpc\":\"2.0\",\"id\":43}");

        drop(tx);
        assert_eq!(h.await.unwrap().unwrap(), CloseReason::Eof);
    });
}

#[test]
fn mcp_nine_mib_line_completes_within_one_second() {
    run(async {
        let server = Rc::new(McpServer::new(ServerConfig::default(), vec![]));
        let (mut tx, srv_in) = duplex(256 * 1024);
        let (srv_out, rx) = duplex(16 * 1024);
        let h = spawn_local({
            let s = Rc::clone(&server);
            async move { s.run(srv_in, srv_out).await }
        });
        let mut lines = BufReader::new(rx).lines();

        let prefix = b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\",\"params\":{\"x\":\"";
        let suffix = b"\"}}\n{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n";
        let payload_len = 9 * 1024 * 1024;
        let started = Instant::now();
        let writer = spawn_local(async move {
            tx.write_all(prefix).await.unwrap();
            let block = vec![b'x'; 64 * 1024];
            let mut left = payload_len;
            while left > 0 {
                let n = left.min(block.len());
                tx.write_all(&block[..n]).await.unwrap();
                left -= n;
            }
            tx.write_all(suffix).await.unwrap();
            tx.flush().await.unwrap();
            drop(tx);
        });
        let r1 = lines.next_line().await.unwrap().unwrap();
        let r2 = lines.next_line().await.unwrap().unwrap();
        let elapsed = started.elapsed();
        writer.await.unwrap();
        assert_eq!(r1, "{\"result\":{},\"jsonrpc\":\"2.0\",\"id\":2}");
        assert_eq!(r2, "{\"result\":{},\"jsonrpc\":\"2.0\",\"id\":3}");
        assert!(elapsed < Duration::from_secs(1), "9 MiB line took {elapsed:?} (>= 1 s)");
        assert_eq!(h.await.unwrap().unwrap(), CloseReason::Eof);
    });
}

#[cfg(unix)]
#[test]
fn mcp_inbox_policy_accept_updates_policy_and_releases_held_messages() {
    run(async {
        let root = temporary("asb-mcp-accept-");
        let root_str = text(root.path());
        let config_dir = format!("{root_str}/.claude");
        let state_dir = format!("{root_str}/.codex/plugin-state/asb-bridge");
        let sock_dir = format!("{root_str}/s");
        let ipc_path = format!("{root_str}/unavailable.sock");
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&state_dir);
        make_dir(&sock_dir);

        let thread_id = random_uuid();
        let test_env = env(&[
            ("HOME", &root_str),
            ("CODEX_HOME", &format!("{root_str}/.codex")),
            ("CLAUDE_CONFIG_DIR", &config_dir),
            ("XDG_STATE_HOME", &format!("{root_str}/xdg-state")),
            ("XDG_RUNTIME_DIR", &format!("{root_str}/xdg-run")),
        ]);

        // Start a live receiver so inbox policy accept can update policy and refresh timers.
        let host = McpDummyHost::new();
        let receiver =
            Bridge::with_env(&thread_id, &config_dir, &state_dir, &ipc_path, host.clone(), test_env.clone()).unwrap();
        let gen0 = receiver.begin_session(None).unwrap().unwrap();
        receiver.start(&sock_dir, &root_str, Some(&gen0)).await.unwrap();

        let bound = Rc::new(RefCell::new(None));
        let tools =
            build_codex_tools(config_dir, state_dir.clone(), ipc_path, test_env, host.clone(), Rc::clone(&bound));
        let server = Rc::new(McpServer::new(ServerConfig::default(), tools));

        let (mut tx, srv_in) = duplex(16 * 1024);
        let (srv_out, rx) = duplex(16 * 1024);
        let h = spawn_local({
            let s = Rc::clone(&server);
            async move { s.run(srv_in, srv_out).await }
        });
        let mut lines = BufReader::new(rx).lines();

        tx.write_all(
            (js::stringify(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": { "elicitation": { "form": {} } },
                    "clientInfo": { "name": "test", "version": "1.0" }
                }
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let _ = lines.next_line().await.unwrap().unwrap();

        // Set policy to hold via MCP elicitation.
        tx.write_all(
            (js::stringify(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "inbox", "arguments": { "view": "policy" }, "_meta": { "threadId": thread_id } }
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let _elicit = lines.next_line().await.unwrap().unwrap();
        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"action\":\"accept\",\"content\":{\"policy\":\"hold\"}}}\n",
        )
        .await
        .unwrap();
        let rep = lines.next_line().await.unwrap().unwrap();
        let parsed: Value = serde_json::from_str(&rep).unwrap();
        let inner: Value = serde_json::from_str(parsed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(inner["action"], "accept");
        assert_eq!(inner["inboundPolicy"], "hold");
        assert_eq!(receiver.policy().unwrap(), Policy::Hold);

        // Insert a held row and release via accept.
        let db = Connection::open(format!("{state_dir}/{thread_id}.sqlite")).unwrap();
        db.execute(
            "INSERT INTO messages (id,peer_id,direction,text,status,kind) VALUES (?,?,'in','held via mcp','held','message')",
            params![random_uuid(), random_uuid()],
        )
        .unwrap();
        tx.write_all(
            (js::stringify(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "inbox", "arguments": { "view": "policy" }, "_meta": { "threadId": thread_id } }
            })) + "\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let _elicit2 = lines.next_line().await.unwrap().unwrap();
        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"action\":\"accept\",\"content\":{\"policy\":\"accept\"}}}\n",
        )
        .await
        .unwrap();
        let rep2 = lines.next_line().await.unwrap().unwrap();
        let parsed2: Value = serde_json::from_str(&rep2).unwrap();
        let inner2: Value = serde_json::from_str(parsed2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(inner2["inboundPolicy"], "accept");
        assert_eq!(inner2["heldCount"], 0);
        assert_eq!(host.submissions.borrow().len(), 1);
        assert!(host.submissions.borrow()[0].ends_with("\nheld via mcp"));

        drop(tx);
        let _ = h.await.unwrap().unwrap();
        let maybe = bound.borrow_mut().take();
        if let Some(b) = maybe {
            b.close().await.unwrap();
        }
        receiver.close().await.unwrap();
    });
}

/// Live comparison of 400 random `initialize` params against baseline 1.26.0 `InitializeRequestSchema.safeParse`
/// in one Bun process. Run with:
/// `ASB_BASELINE=/path/to/baseline-1.26 rcargo test --offline -p asb-bridge --test baseline random_initialize -- --ignored`
#[cfg(unix)]
#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn random_initialize_params_match_baseline_1_26_0() {
    use serde_json::Map;
    use std::process::Stdio;
    use tokio::process::Command;

    struct Rng(u32);
    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_add(0x6d2b_79f5);
            let mut t = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
            t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
            t ^ (t >> 14)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
        fn chance(&mut self, num: usize, den: usize) -> bool {
            self.below(den) < num
        }
    }

    fn rand_any(rng: &mut Rng, depth: usize) -> Value {
        match rng.below(if depth == 0 { 8 } else { 6 }) {
            0 => Value::Null,
            1 => json!(rng.chance(1, 2)),
            2 => json!(rng.below(5) as i64),
            3 => json!(["", "light", "dark", "other", "2025-06-18"][rng.below(5)]),
            4 => json!([]),
            5 => json!({}),
            6 => {
                let mut m = Map::new();
                for k in ["a", "b", "0"] {
                    if rng.chance(1, 2) {
                        m.insert(k.into(), rand_any(rng, depth + 1));
                    }
                }
                Value::Object(m)
            }
            _ => json!([rand_any(rng, depth + 1)]),
        }
    }

    fn rand_record(rng: &mut Rng) -> Value {
        if rng.chance(1, 3) {
            return rand_any(rng, 1);
        }
        let mut m = Map::new();
        // Deliberately include an array-index key `"0"` alongside non-index keys to verify JS key order.
        for k in ["b", "0", "a", "ext/1"] {
            if rng.chance(1, 2) {
                m.insert(k.into(), rand_any(rng, 1));
            }
        }
        Value::Object(m)
    }

    fn rand_icon(rng: &mut Rng) -> Value {
        if rng.chance(1, 4) {
            return rand_any(rng, 1);
        }
        let mut m = Map::new();
        if rng.chance(4, 5) {
            m.insert("src".into(), if rng.chance(2, 3) { json!("https://x/i.png") } else { rand_any(rng, 1) });
        }
        if rng.chance(1, 2) {
            m.insert("mimeType".into(), rand_any(rng, 1));
        }
        if rng.chance(1, 2) {
            if rng.chance(1, 2) {
                let len = rng.below(4);
                m.insert("sizes".into(), Value::Array((0..len).map(|_| rand_any(rng, 1)).collect()));
            } else {
                m.insert("sizes".into(), rand_any(rng, 1));
            }
        }
        if rng.chance(1, 2) {
            m.insert("theme".into(), rand_any(rng, 1));
        }
        if rng.chance(1, 4) {
            m.insert("extra".into(), rand_any(rng, 1));
        }
        Value::Object(m)
    }

    fn rand_params(rng: &mut Rng) -> Value {
        let mut p = Map::new();
        if rng.chance(5, 6) {
            p.insert("protocolVersion".into(), if rng.chance(3, 4) { json!("2025-06-18") } else { rand_any(rng, 1) });
        }
        if rng.chance(5, 6) {
            if rng.chance(1, 5) {
                p.insert("capabilities".into(), rand_any(rng, 1));
            } else {
                let mut caps = Map::new();
                if rng.chance(1, 2) {
                    caps.insert("experimental".into(), rand_record(rng));
                }
                if rng.chance(1, 2) {
                    if rng.chance(1, 3) {
                        caps.insert("sampling".into(), rand_any(rng, 1));
                    } else {
                        let mut s = Map::new();
                        if rng.chance(1, 2) {
                            s.insert("context".into(), rand_any(rng, 1));
                        }
                        if rng.chance(1, 2) {
                            s.insert("tools".into(), rand_any(rng, 1));
                        }
                        caps.insert("sampling".into(), Value::Object(s));
                    }
                }
                if rng.chance(1, 2) {
                    if rng.chance(1, 3) {
                        caps.insert("elicitation".into(), rand_any(rng, 1));
                    } else {
                        let mut e = Map::new();
                        if rng.chance(1, 2) {
                            if rng.chance(1, 2) {
                                let mut f = Map::new();
                                if rng.chance(1, 2) {
                                    f.insert("applyDefaults".into(), rand_any(rng, 1));
                                }
                                e.insert("form".into(), Value::Object(f));
                            } else {
                                e.insert("form".into(), rand_any(rng, 1));
                            }
                        }
                        if rng.chance(1, 2) {
                            e.insert("url".into(), rand_any(rng, 1));
                        }
                        caps.insert("elicitation".into(), Value::Object(e));
                    }
                }
                if rng.chance(1, 2) {
                    if rng.chance(1, 3) {
                        caps.insert("roots".into(), rand_any(rng, 1));
                    } else {
                        let mut r = Map::new();
                        if rng.chance(1, 2) {
                            r.insert("listChanged".into(), rand_any(rng, 1));
                        }
                        caps.insert("roots".into(), Value::Object(r));
                    }
                }
                if rng.chance(1, 2) {
                    if rng.chance(1, 3) {
                        caps.insert("tasks".into(), rand_any(rng, 1));
                    } else {
                        let mut t = Map::new();
                        if rng.chance(1, 2) {
                            t.insert("list".into(), rand_any(rng, 1));
                        }
                        if rng.chance(1, 2) {
                            t.insert("cancel".into(), rand_any(rng, 1));
                        }
                        if rng.chance(1, 2) {
                            if rng.chance(1, 3) {
                                t.insert("requests".into(), rand_any(rng, 1));
                            } else {
                                let mut req = Map::new();
                                if rng.chance(1, 2) {
                                    if rng.chance(1, 2) {
                                        let mut rs = Map::new();
                                        if rng.chance(1, 2) {
                                            rs.insert("createMessage".into(), rand_any(rng, 1));
                                        }
                                        req.insert("sampling".into(), Value::Object(rs));
                                    } else {
                                        req.insert("sampling".into(), rand_any(rng, 1));
                                    }
                                }
                                if rng.chance(1, 2) {
                                    if rng.chance(1, 2) {
                                        let mut re = Map::new();
                                        if rng.chance(1, 2) {
                                            re.insert("create".into(), rand_any(rng, 1));
                                        }
                                        req.insert("elicitation".into(), Value::Object(re));
                                    } else {
                                        req.insert("elicitation".into(), rand_any(rng, 1));
                                    }
                                }
                                t.insert("requests".into(), Value::Object(req));
                            }
                        }
                        caps.insert("tasks".into(), Value::Object(t));
                    }
                }
                if rng.chance(1, 2) {
                    caps.insert("extensions".into(), rand_record(rng));
                }
                if rng.chance(1, 4) {
                    caps.insert("customCap".into(), rand_any(rng, 1));
                }
                p.insert("capabilities".into(), Value::Object(caps));
            }
        }
        if rng.chance(5, 6) {
            if rng.chance(1, 5) {
                p.insert("clientInfo".into(), rand_any(rng, 1));
            } else {
                let mut ci = Map::new();
                if rng.chance(4, 5) {
                    ci.insert("name".into(), if rng.chance(2, 3) { json!("c") } else { rand_any(rng, 1) });
                }
                if rng.chance(1, 2) {
                    ci.insert("title".into(), rand_any(rng, 1));
                }
                if rng.chance(1, 2) {
                    if rng.chance(2, 3) {
                        let len = rng.below(4);
                        ci.insert("icons".into(), Value::Array((0..len).map(|_| rand_icon(rng)).collect()));
                    } else {
                        ci.insert("icons".into(), rand_any(rng, 1));
                    }
                }
                if rng.chance(4, 5) {
                    ci.insert("version".into(), if rng.chance(2, 3) { json!("1") } else { rand_any(rng, 1) });
                }
                if rng.chance(1, 2) {
                    ci.insert("websiteUrl".into(), rand_any(rng, 1));
                }
                if rng.chance(1, 2) {
                    ci.insert("description".into(), rand_any(rng, 1));
                }
                if rng.chance(1, 4) {
                    ci.insert("extra".into(), rand_any(rng, 1));
                }
                p.insert("clientInfo".into(), Value::Object(ci));
            }
        }
        Value::Object(p)
    }

    run(async {
        let baseline = std::env::var("ASB_BASELINE").expect("set ASB_BASELINE");
        let mut rng = Rng(2026_1224);
        let cases: Vec<Value> = (0..400).map(|_| rand_params(&mut rng)).collect();

        // Ask baseline 1.26.0 `InitializeRequestSchema.safeParse` for all 400 cases in one Bun process.
        let script = format!(
            "const {{ InitializeRequestSchema }} = await import({types_path});\n\
             const cases = JSON.parse(await Bun.stdin.text());\n\
             const out = cases.map(params => {{\n\
               const r = InitializeRequestSchema.safeParse({{ method: 'initialize', params }});\n\
               return r.success ? null : JSON.stringify(r.error.issues, null, 2);\n\
             }});\n\
             process.stdout.write(JSON.stringify(out));",
            types_path = js::stringify(&json!(format!(
                "{baseline}/bridge/node_modules/@modelcontextprotocol/sdk/dist/esm/types.js"
            )))
        );
        let mut child = Command::new("bun")
            .arg("-e")
            .arg(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn bun");
        let mut bun_in = child.stdin.take().unwrap();
        bun_in.write_all(js::stringify(&Value::Array(cases.clone())).as_bytes()).await.unwrap();
        drop(bun_in);
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success(), "bun failed: {}", String::from_utf8_lossy(&output.stderr));
        let expected: Vec<Option<String>> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(expected.len(), cases.len());

        // Run all 400 cases through our Rust `McpServer` in one session and compare exact replies.
        let server = Rc::new(McpServer::new(ServerConfig::default(), vec![]));
        let (mut tx, srv_in) = duplex(64 * 1024);
        let (srv_out, rx) = duplex(64 * 1024);
        let h = spawn_local({
            let s = Rc::clone(&server);
            async move { s.run(srv_in, srv_out).await }
        });
        let mut lines = BufReader::new(rx).lines();
        let mut diffs = Vec::new();
        for (i, params) in cases.iter().enumerate() {
            let req = json!({ "jsonrpc": "2.0", "id": i + 1, "method": "initialize", "params": params });
            tx.write_all((js::stringify(&req) + "\n").as_bytes()).await.unwrap();
            let line = lines.next_line().await.unwrap().unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            let actual = reply.get("error").and_then(|e| e["message"].as_str()).map(str::to_owned);
            if actual != expected[i] {
                diffs.push(format!(
                    "case {i} params={}:\n  expected: {:?}\n  actual:   {:?}",
                    js::stringify(params),
                    expected[i],
                    actual
                ));
            }
        }
        drop(tx);
        let _ = h.await.unwrap().unwrap();
        assert!(diffs.is_empty(), "random initialize differences ({}):\n{}", diffs.len(), diffs.join("\n"));
    });
}
