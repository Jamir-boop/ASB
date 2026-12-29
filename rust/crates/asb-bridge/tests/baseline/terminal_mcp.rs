//! Byte-for-byte MCP stdio comparison for `agy` and `mcode` servers against 1.26.0 Bun,
//! plus elicitation, changed-conversation, corrupted-own-registry-row (BRH-354), and error cases.

use std::cell::RefCell;
use std::fs;
use std::process::Stdio;
use std::rc::Rc;
use std::time::Duration;

use asb_bridge::agy::{AgyBindConfig, AgyBinding, run_agy_server_io};
use asb_bridge::keeper::KeeperIdentity;
use asb_bridge::mcode::{McodeBindConfig, McodeBinding, run_mcode_server_io};
use asb_core::agy::records::{AgyRecord, AgyState};
use asb_core::focus::ProcessIdentity;
use asb_core::js;
use asb_core::mcode::live::mcode_bridge_id;
use asb_core::path::join;
use asb_core::platform::{Env, Platform, current_env};
use asb_core::platform_paths::{executable_file, find_bun};
use asb_core::process::random_uuid;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, duplex};
use tokio::process::Command;
use tokio::task::spawn_local;

use crate::support::run;

fn temp_dir(prefix: &str) -> TempDir {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

fn env_from(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}

/// Normalizes volatile fields (replyAddress, name, updatedAt) inside JSON-RPC tool text payloads so
/// live Rust vs 1.26.0 Bun responses compare strictly byte for byte on structure, keys, order, and wording.
fn normalize_mcp_line(line: &str) -> String {
    let mut val: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("invalid json line: {e}: {line}"));
    // The version of the Bridge differs from the baseline (D-105).
    if let Some(version) = val.pointer_mut("/result/serverInfo/version") {
        *version = json!("<VERSION>");
    }
    if let Some(text) = val.pointer_mut("/result/content/0/text").and_then(|v| v.as_str().map(str::to_owned))
        && let Ok(mut inner) = serde_json::from_str::<Value>(&text)
    {
        if let Some(obj) = inner.as_object_mut() {
            if obj.get("replyAddress").is_some_and(Value::is_string) {
                obj.insert("replyAddress".into(), Value::String("<REPLY_ADDR>".into()));
            }
            if obj.get("name").is_some_and(Value::is_string) {
                obj.insert("name".into(), Value::String("<NAME>".into()));
            }
            if let Some(rt) = obj.get_mut("runtime").and_then(Value::as_object_mut)
                && rt.get("updated_at").is_some_and(Value::is_number)
            {
                rt.insert("updated_at".into(), json!(0));
            }
        }
        *val.pointer_mut("/result/content/0/text").unwrap() = Value::String(js::stringify(&inner));
    }
    js::stringify(&val)
}

async fn exchange_mcp_script(
    mut writer: impl tokio::io::AsyncWrite + Unpin,
    mut reader: BufReader<impl tokio::io::AsyncRead + Unpin>,
    provider: &str,
    conv_id: &str,
    with_elicitation: bool,
    elicit_action: &str,
    elicit_policy: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    let meta =
        if provider == "agy" { json!({ "antigravity.google/root_conversation_id": conv_id }) } else { json!({}) };
    let caps = if with_elicitation { json!({ "elicitation": { "form": {} } }) } else { json!({}) };

    async fn send_and_read(
        w: &mut (impl tokio::io::AsyncWrite + Unpin),
        r: &mut BufReader<impl tokio::io::AsyncRead + Unpin>,
        msg: &Value,
    ) -> String {
        let mut line = js::stringify(msg);
        line.push('\n');
        w.write_all(line.as_bytes()).await.unwrap();
        w.flush().await.unwrap();
        let mut reply = String::new();
        let n = r.read_line(&mut reply).await.unwrap();
        assert!(n > 0, "unexpected EOF waiting for reply to {msg}");
        reply.trim_end_matches(['\r', '\n']).to_owned()
    }

    // 1. initialize
    out.push(
        send_and_read(
            &mut writer,
            &mut reader,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": caps,
                    "clientInfo": { "name": "oracle", "version": "1.0" }
                }
            }),
        )
        .await,
    );

    // 2. tools/list
    out.push(
        send_and_read(
            &mut writer,
            &mut reader,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        )
        .await,
    );

    // 3. status
    out.push(
        send_and_read(
            &mut writer,
            &mut reader,
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "status", "arguments": {}, "_meta": meta } }),
        )
        .await,
    );

    // 4. list_sessions
    out.push(
        send_and_read(
            &mut writer,
            &mut reader,
            &json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "list_sessions", "arguments": {}, "_meta": meta } }),
        )
        .await,
    );

    // 5. send_message with invalid args (exercises send_message handler after current(meta))
    out.push(
        send_and_read(
            &mut writer,
            &mut reader,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "send_message", "arguments": { "sessionId": "not-a-uuid", "text": "hi" }, "_meta": meta }
            }),
        )
        .await,
    );

    // 6. send_message with wrong caller meta (agy rejects, mcode checks input)
    out.push(
        send_and_read(
            &mut writer,
            &mut reader,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": { "name": "status", "arguments": {}, "_meta": { "antigravity.google/root_conversation_id": random_uuid() } }
            }),
        )
        .await,
    );

    // 7. inbox held (no instruction field, unlike Codex)
    out.push(
        send_and_read(
            &mut writer,
            &mut reader,
            &json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "inbox", "arguments": { "view": "held" }, "_meta": meta } }),
        )
        .await,
    );

    // 8. inbox policy (with or without elicitation capability)
    let policy_req = json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "tools/call",
        "params": { "name": "inbox", "arguments": { "view": "policy" }, "_meta": meta }
    });
    if !with_elicitation {
        out.push(send_and_read(&mut writer, &mut reader, &policy_req).await);
    } else {
        // Server sends elicitation/create request first, then client replies, then server finishes tools/call id=8.
        let elicit_line = send_and_read(&mut writer, &mut reader, &policy_req).await;
        out.push(elicit_line.clone());
        let elicit_msg: Value = serde_json::from_str(&elicit_line).unwrap();
        let req_id = elicit_msg["id"].clone();
        let reply_result = if let Some(pol) = elicit_policy {
            json!({ "action": elicit_action, "content": { "policy": pol } })
        } else {
            json!({ "action": elicit_action })
        };
        let final_line =
            send_and_read(&mut writer, &mut reader, &json!({ "jsonrpc": "2.0", "id": req_id, "result": reply_result }))
                .await;
        out.push(final_line);
    }

    drop(writer);
    out
}

#[test]
fn agy_and_mcode_mcp_elicitation_conversation_change_and_corrupted_registry_row() {
    run(async {
        for provider in ["agy", "mcode"] {
            let root = temp_dir("asb-mcp-unit-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let config = join(&[&root_str, "claude"]);
            let env = env_from(&[("HOME", &root_str), ("XDG_RUNTIME_DIR", &root_str), ("CLAUDE_CONFIG_DIR", &config)]);
            let id1 = if provider == "agy" { random_uuid() } else { format!("mvs_{}", "1".repeat(32)) };
            let id2 = if provider == "agy" { random_uuid() } else { format!("mvs_{}", "2".repeat(32)) };
            let make_rec = |cid: &str, at: f64| AgyRecord {
                conversation_id: cid.into(),
                workspace: root_str.clone(),
                state: AgyState::Idle,
                state_at_ms: at,
                created_at_ms: at,
                process: Some(ProcessIdentity { pid: std::process::id(), start_ticks: "777".into() }),
                kitty_window_id: None,
                kitty_pid: None,
                kitty_listen_on: None,
                background: false,
                transcript_mtime_path: None,
                event: Some("SessionStart".into()),
                parent_conversation_id: None,
                agent_name: None,
            };
            let rows = Rc::new(RefCell::new(vec![make_rec(&id1, 1000.0)]));
            let rows_r = Rc::clone(&rows);

            let (client_in, server_in) = duplex(64 * 1024);
            let (server_out, client_out) = duplex(64 * 1024);

            let server_task = if provider == "agy" {
                let mut cfg = AgyBindConfig::new(
                    Some(ProcessIdentity { pid: std::process::id(), start_ticks: "777".into() }),
                    env.clone(),
                    root_str.clone(),
                    Platform::Linux,
                );
                cfg.kitty_delivery = false;
                cfg.read = Rc::new(move || {
                    let r = rows_r.borrow().clone();
                    Box::pin(async move { Ok(r) })
                });
                cfg.start_of = Rc::new(|_| Box::pin(async { Some("777".to_owned()) }));
                let binding = AgyBinding::new(cfg);
                binding.tick().await.unwrap();
                spawn_local(async move {
                    run_agy_server_io(binding, env, server_in, server_out, Duration::from_secs(60), false)
                        .await
                        .unwrap();
                })
            } else {
                let mut cfg = McodeBindConfig::new(
                    Some(KeeperIdentity {
                        agy_pid: std::process::id(),
                        agy_start_ticks: "777".into(),
                        kitty_pid: None,
                        kitty_window_id: None,
                        kitty_listen_on: None,
                    }),
                    env.clone(),
                    root_str.clone(),
                    Platform::Linux,
                    None,
                );
                cfg.kitty_delivery = false;
                cfg.records_dir = join(&[&root_str, "records"]);
                cfg.read = Rc::new(move || {
                    let r = rows_r.borrow().clone();
                    Box::pin(async move { Ok(r) })
                });
                cfg.start_of = Rc::new(|_| Box::pin(async { Some("777".to_owned()) }));
                let binding = McodeBinding::new(cfg).unwrap();
                binding.tick().await.unwrap();
                spawn_local(async move {
                    run_mcode_server_io(
                        binding,
                        None,
                        String::new(),
                        env,
                        Rc::new(|| true),
                        server_in,
                        server_out,
                        Duration::from_secs(60),
                        false,
                    )
                    .await
                    .unwrap();
                })
            };

            let mut w = client_in;
            let mut r = BufReader::new(client_out);
            let meta =
                if provider == "agy" { json!({ "antigravity.google/root_conversation_id": id1 }) } else { json!({}) };

            // Initialize with elicitation.
            let init = json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2025-11-25", "capabilities": { "elicitation": { "form": {} } }, "clientInfo": { "name": "t", "version": "1" } }
            });
            w.write_all(format!("{}\n", js::stringify(&init)).as_bytes()).await.unwrap();
            let mut line = String::new();
            r.read_line(&mut line).await.unwrap();

            // BRH-354: empty/corrupted own registry row -> poll throws Bun JSON parse error, surfaced as isError with no prefix.
            let own_row = join(&[&config, "sessions", &format!("{}.json", std::process::id())]);
            let saved_row = fs::read_to_string(&own_row).unwrap();
            fs::write(&own_row, "").unwrap();
            let status_req = json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "status", "arguments": {}, "_meta": meta }
            });
            w.write_all(format!("{}\n", js::stringify(&status_req)).as_bytes()).await.unwrap();
            line.clear();
            r.read_line(&mut line).await.unwrap();
            let st_reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(st_reply["result"]["isError"], true);
            assert_eq!(st_reply["result"]["content"][0]["text"], "JSON Parse error: Unexpected EOF");
            // Restore valid own registry row before elicitation checks.
            fs::write(&own_row, &saved_row).unwrap();
            let _ = mcode_bridge_id;

            // Elicitation decline keeps policy default; accept changes to hold.
            for (req_id, action, pol, expected_policy) in
                [(3, "decline", None, "default"), (4, "accept", Some("hold"), "hold")]
            {
                let req = json!({
                    "jsonrpc": "2.0", "id": req_id, "method": "tools/call",
                    "params": { "name": "inbox", "arguments": { "view": "policy" }, "_meta": meta }
                });
                w.write_all(format!("{}\n", js::stringify(&req)).as_bytes()).await.unwrap();
                line.clear();
                r.read_line(&mut line).await.unwrap();
                let elicit: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(elicit["method"], "elicitation/create");
                assert!(elicit["params"]["requestedSchema"]["properties"]["policy"].get("enumNames").is_none());
                let ans = if let Some(p) = pol {
                    json!({ "jsonrpc": "2.0", "id": elicit["id"], "result": { "action": action, "content": { "policy": p } } })
                } else {
                    json!({ "jsonrpc": "2.0", "id": elicit["id"], "result": { "action": action } })
                };
                w.write_all(format!("{}\n", js::stringify(&ans)).as_bytes()).await.unwrap();
                line.clear();
                r.read_line(&mut line).await.unwrap();
                let tool_rep: Value = serde_json::from_str(&line).unwrap();
                let body: Value =
                    serde_json::from_str(tool_rep["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(body["action"], action);
                assert_eq!(body["inboundPolicy"], expected_policy);
            }

            // Switch conversation before next tool call: tick() inside current() replaces the binding -> exact error!
            rows.replace(vec![make_rec(&id2, 2000.0)]);
            let req = json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "status", "arguments": {}, "_meta": meta }
            });
            w.write_all(format!("{}\n", js::stringify(&req)).as_bytes()).await.unwrap();
            line.clear();
            r.read_line(&mut line).await.unwrap();
            let changed_rep: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(changed_rep["result"]["isError"], true);
            let expected_err = if provider == "agy" {
                // agy's caller check fails first after tick switches conversationId to id2.
                "The agy MCP caller does not match the bound conversation. Nothing sent."
            } else {
                "The MiniMax Code session changed. Nothing sent."
            };
            assert_eq!(changed_rep["result"]["content"][0]["text"], expected_err);

            drop(w);
            server_task.await.unwrap();
        }
    });
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn oracle_agy_and_mcode_mcp_stdio_matches_baseline_byte_for_byte() {
    let baseline = std::env::var("ASB_BASELINE").expect("set ASB_BASELINE");
    let bun_bin = find_bun(Platform::CURRENT, &current_env(), executable_file).unwrap().expect("Bun is not on PATH");
    let peer_script = join(&[env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", "terminal-mcp-peer.mjs"]);

    run(async {
        for provider in ["agy", "mcode"] {
            for (with_elicit, action, pol) in
                [(false, "", None), (true, "accept", Some("hold")), (true, "cancel", None)]
            {
                let conv_id = if provider == "agy" { random_uuid() } else { format!("mvs_{}", "f".repeat(32)) };
                let make_rec_json = |pid: u32, ws: &str| {
                    json!([{
                        "conversationId": conv_id,
                        "workspace": ws,
                        "state": "idle",
                        "stateAtMs": 1_000_000,
                        "createdAtMs": 1_000_000,
                        "agyPid": pid,
                        "agyStartTicks": "777",
                        "event": "SessionStart",
                    }])
                };

                // Run Rust server in-process.
                let rust_root = temp_dir("asb-mcp-rust-");
                let rust_str = rust_root.path().to_str().unwrap().to_owned();
                let rust_cfg = join(&[&rust_str, "claude"]);
                let rust_env =
                    env_from(&[("HOME", &rust_str), ("XDG_RUNTIME_DIR", &rust_str), ("CLAUDE_CONFIG_DIR", &rust_cfg)]);
                let rec = AgyRecord {
                    conversation_id: conv_id.clone(),
                    workspace: rust_str.clone(),
                    state: AgyState::Idle,
                    state_at_ms: 1_000_000.0,
                    created_at_ms: 1_000_000.0,
                    process: Some(ProcessIdentity { pid: std::process::id(), start_ticks: "777".into() }),
                    kitty_window_id: None,
                    kitty_pid: None,
                    kitty_listen_on: None,
                    background: false,
                    transcript_mtime_path: None,
                    event: Some("SessionStart".into()),
                    parent_conversation_id: None,
                    agent_name: None,
                };
                let (c_in, s_in) = duplex(64 * 1024);
                let (s_out, c_out) = duplex(64 * 1024);
                let server_task = if provider == "agy" {
                    let mut cfg = AgyBindConfig::new(
                        Some(ProcessIdentity { pid: std::process::id(), start_ticks: "777".into() }),
                        rust_env.clone(),
                        rust_str.clone(),
                        Platform::Linux,
                    );
                    cfg.kitty_delivery = false;
                    cfg.read = Rc::new(move || {
                        let r = rec.clone();
                        Box::pin(async move { Ok(vec![r]) })
                    });
                    cfg.start_of = Rc::new(|_| Box::pin(async { Some("777".to_owned()) }));
                    let binding = AgyBinding::new(cfg);
                    binding.tick().await.unwrap();
                    spawn_local(async move {
                        run_agy_server_io(binding, rust_env, s_in, s_out, Duration::from_secs(60), false)
                            .await
                            .unwrap();
                    })
                } else {
                    let mut cfg = McodeBindConfig::new(
                        Some(KeeperIdentity {
                            agy_pid: std::process::id(),
                            agy_start_ticks: "777".into(),
                            kitty_pid: None,
                            kitty_window_id: None,
                            kitty_listen_on: None,
                        }),
                        rust_env.clone(),
                        rust_str.clone(),
                        Platform::Linux,
                        None,
                    );
                    cfg.kitty_delivery = false;
                    cfg.records_dir = join(&[&rust_str, "records"]);
                    cfg.read = Rc::new(move || {
                        let r = rec.clone();
                        Box::pin(async move { Ok(vec![r]) })
                    });
                    cfg.start_of = Rc::new(|_| Box::pin(async { Some("777".to_owned()) }));
                    let binding = McodeBinding::new(cfg).unwrap();
                    binding.tick().await.unwrap();
                    spawn_local(async move {
                        run_mcode_server_io(
                            binding,
                            None,
                            String::new(),
                            rust_env,
                            Rc::new(|| true),
                            s_in,
                            s_out,
                            Duration::from_secs(60),
                            false,
                        )
                        .await
                        .unwrap();
                    })
                };
                let rust_lines =
                    exchange_mcp_script(c_in, BufReader::new(c_out), provider, &conv_id, with_elicit, action, pol)
                        .await;
                server_task.await.unwrap();

                // Run 1.26.0 Bun peer over real stdio.
                let bun_root = temp_dir("asb-mcp-bun-");
                let bun_str = bun_root.path().to_str().unwrap().to_owned();
                let bun_cfg = join(&[&bun_str, "claude"]);
                let records_file = join(&[&bun_str, "records.json"]);
                let mut child = Command::new(&bun_bin)
                    .args([&peer_script, &baseline, provider, &bun_str, &records_file, &conv_id])
                    .current_dir(join(&[&baseline, "bridge"]))
                    .env_clear()
                    .env("HOME", &bun_str)
                    .env("XDG_RUNTIME_DIR", &bun_str)
                    .env("CLAUDE_CONFIG_DIR", &bun_cfg)
                    .env("PATH", std::env::var("PATH").unwrap_or_default())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit())
                    .spawn()
                    .expect("spawn bun terminal-mcp-peer");
                let bun_pid = child.id().unwrap();
                fs::write(&records_file, make_rec_json(bun_pid, &bun_str).to_string()).unwrap();

                let bun_lines = exchange_mcp_script(
                    child.stdin.take().unwrap(),
                    BufReader::new(child.stdout.take().unwrap()),
                    provider,
                    &conv_id,
                    with_elicit,
                    action,
                    pol,
                )
                .await;
                let status = child.wait().await.unwrap();
                assert!(status.success(), "bun peer failed: {status}");

                assert_eq!(rust_lines.len(), bun_lines.len());
                for (idx, (r_line, b_line)) in rust_lines.iter().zip(&bun_lines).enumerate() {
                    let r_norm = normalize_mcp_line(r_line);
                    let b_norm = normalize_mcp_line(b_line);
                    assert_eq!(
                        r_norm, b_norm,
                        "MCP diff for {provider} (elicit={with_elicit}, action={action}) at msg #{idx}:\n  rust: {r_norm}\n  bun : {b_norm}"
                    );
                }
            }
        }
    });
}
