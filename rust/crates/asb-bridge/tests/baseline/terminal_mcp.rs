//! MCP elicitation, changed conversations and corrupted registry rows for agy and mcode.

use std::cell::RefCell;
use std::fs;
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
use asb_core::platform::{Env, Platform};
use asb_core::process::random_uuid;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, duplex};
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
