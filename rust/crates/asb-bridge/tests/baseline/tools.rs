//! `bridge/test/tools.test.ts` without the tests of the MCP server (5B), and the list of `protocol.test.ts`.

use asb_bridge::peer::inbox;
use asb_bridge::tools::{SendMessage, SendTarget, list_sessions, send_message_input};
use asb_core::js::{self, Lossless};
use asb_core::process::random_uuid;
use serde_json::{Value, json};

#[cfg(target_os = "linux")]
#[test]
fn list_sessions_shows_compact_reference_and_full_reference() {
    use crate::support::{Reply, env, fake_engine, make_dir, run, temporary, text, write};
    run(async {
        let root = temporary("asb-tools-compact-");
        let root = text(root.path());
        let (config_dir, sockets) = (format!("{root}/claude"), format!("{root}/socks"));
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&sockets);
        let (caller, local, remote, machine) = (random_uuid(), random_uuid(), random_uuid(), "b".repeat(16));
        let local_full = format!("asb:1/{}/codex/{}/codex:{local}", "a".repeat(16), "ab".repeat(16));
        let remote_full = format!("asb:1/{machine}/codex/{}/codex:{remote}", "cd".repeat(16));
        let inbox = inbox(&sockets, |_| Ok(()), Some("peer.sock"), None).unwrap();
        let pid = std::process::id();
        let row = json!({ "pid": pid, "sessionId": local, "cwd": "/tmp", "name": "codex-local-aa", "peerProtocol": 1,
            "entrypoint": "codex-asb-bridge", "messagingSocketPath": &inbox.address["uds:".len()..], "status": "idle" });
        write(&format!("{config_dir}/sessions/{pid}.json"), &row);
        let peers = json!({ "peers": [{ "machineId": machine, "machineName": "beta", "online": true, "sessionId": remote, "name": "task",
            "agent": "codex", "status": "idle" }, { "machineId": machine, "machineName": "beta", "online": true, "sessionId": local, "name": "copy",
            "agent": "codex", "status": "idle" }] });
        let references = json!({ "apiVersion": 1, "ok": true, "pid": pid,
            "local": [{ "sessionId": local, "reference": local_full, "compactReference": "asb:aaaa/abcdefgh" }],
            "remote": [{ "machineId": machine, "sessionId": remote, "reference": remote_full, "compactReference": "asb:bbbb/23456723" }] });
        let engine = fake_engine(&format!("{root}/run"), move |call| match &*call.route {
            "/api/relay/remote-peers" => Reply::Json(peers.clone()),
            "/api/agent/list-references" => Reply::Json(references.clone()),
            _ => Reply::Status(404),
        })
        .await;
        let env = env(&[
            ("XDG_RUNTIME_DIR", &format!("{root}/run")),
            ("XDG_STATE_HOME", &format!("{root}/state")),
            ("HOME", &root),
        ]);
        let listed = list_sessions(&caller, &config_dir, None, &env).await.unwrap();
        let listed = js::stringify_lossless(&Lossless::Array(listed));
        // The second remote entry has a local session ID and no reference, so nothing can reach it.
        let wanted = json!([
            { "sessionId": local, "name": "codex-local-aa", "agent": "codex", "cwd": "/tmp", "status": "idle", "reference": "asb:aaaa/abcdefgh",
                "fullReference": local_full },
            { "sessionId": remote, "name": "beta-task", "agent": "codex", "status": "idle", "remote": true, "machine": "beta",
                "reference": "asb:bbbb/23456723", "fullReference": remote_full },
        ]);
        assert_eq!(listed, js::stringify(&wanted));
        let mut routes = engine.routes();
        routes.sort();
        assert_eq!(routes, ["/api/agent/list-references", "/api/relay/remote-peers"]);
        let call = engine.calls.borrow().iter().find(|call| call.method == "POST").unwrap().json();
        let caller_body = json!({ "runtimeSessionId": caller, "configDir": config_dir });
        assert_eq!(call, json!({ "caller": caller_body, "hostCheck": true, "compact": true }));
        for (part, count) in [("BETA-t", 1), ("codex", 1), ("", 2), ("zzz", 0)] {
            assert_eq!(
                list_sessions(&caller, &config_dir, Some(&part.into()), &env).await.unwrap().len(),
                count,
                "{part}"
            );
        }
        inbox.close().await.unwrap();
    });
}

fn refusal(arguments: Value) -> String {
    send_message_input(&arguments.into()).unwrap_err().to_string()
}

#[test]
fn send_message_accepts_a_compact_reference_and_rejects_a_malformed_reference() {
    let input = send_message_input(&json!({ "reference": "asb:0123/abcdefgh", "text": "hello" }).into()).unwrap();
    let target = SendTarget::Reference("asb:0123/abcdefgh".into());
    assert_eq!(input, SendMessage { target, text: Some("hello".into()), notify_when_idle: false });
    for bad in ["not-a-ref", "asb:0123/abcd ef", &format!("asb:{}", "x".repeat(381))] {
        assert_eq!(
            refusal(json!({ "reference": bad, "text": "hello" })),
            "Input validation error: reference must be a session reference (asb:<m>/<h> or asb:1/...). Nothing sent."
        );
    }
}

/// `send_message refuses a bad sessionId or reference with a tool error` of `protocol.test.ts`: the texts and their order. The part with a real
/// caller is for 5B.
#[test]
fn send_message_checks_the_session_id_then_the_reference_and_then_the_count() {
    const SESSION: &str = "Input validation error: sessionId must be a UUID from list_sessions. Nothing sent.";
    const REFERENCE: &str =
        "Input validation error: reference must be a session reference (asb:<m>/<h> or asb:1/...). Nothing sent.";
    let id = random_uuid();
    for session in ["not-a-uuid", &format!("{id} "), "12345678-1234-0234-8234-123456789012", &"x".repeat(100_000)] {
        assert_eq!(refusal(json!({ "sessionId": session, "notify_when_idle": true, "reference": "asb:x" })), SESSION);
    }
    assert_eq!(refusal(json!({ "sessionId": id, "reference": "asb:1/ x" })), REFERENCE);
    assert_eq!(refusal(json!({ "reference": format!("codex/{id}") })), REFERENCE);
    const ONE: &str = "Give exactly one of sessionId or reference.";
    assert_eq!(refusal(json!({})), ONE);
    assert_eq!(refusal(json!({ "sessionId": id, "reference": "asb:x" })), ONE);
    assert!(refusal(json!({ "sessionId": 3 })).contains("expected string, received number"));
    // A length that is no number for JavaScript: the agent sees only this text.
    assert_eq!(refusal(json!({ "text": { "length": { "toString": 1 } } })), "No default value");
}

/// The list part of three tests of `protocol.test.ts` that start the MCP server there: the order, the shown fields, and the filter.
#[cfg(target_os = "linux")]
#[test]
fn list_sessions_formats_orders_and_filters_local_sessions_and_excludes_the_caller_and_relay_proxies() {
    use crate::support::{env, make_dir, run, temporary, text, write};
    use asb_bridge::placeholder::{placeholder_command, spawn_placeholder};
    use asb_core::platform::{Platform, current_env};
    run(async {
        let root = temporary("asb-list-");
        let root = text(root.path());
        let (config_dir, sockets) = (format!("{root}/claude"), format!("{root}/s"));
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&sockets);
        let inbox = inbox(&sockets, |_| Ok(()), None, None).unwrap();
        let socket = &inbox.address["uds:".len()..];
        let command = placeholder_command(Platform::CURRENT, &current_env());
        let children: Vec<_> = (0..5).map(|_| spawn_placeholder(&command, &current_env()).unwrap()).collect();
        let put = |index: usize, fields: Value| {
            let pid = children[index].id().unwrap();
            let id = random_uuid();
            let mut row =
                json!({ "pid": pid, "sessionId": id, "messagingSocketPath": socket, "cwd": root, "peerProtocol": 1 });
            row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            write(&format!("{config_dir}/sessions/{pid}.json"), &row);
            id
        };
        let env = env(&[("XDG_RUNTIME_DIR", &root), ("HOME", &root)]);
        let caller = put(0, json!({ "name": "caller" }));
        let none = put(1, json!({ "name": "none" }));
        put(2, json!({ "name": "proxy", "entrypoint": "asb-relay" }));
        for [late, early] in [[3, 4], [4, 3]] {
            put(late, json!({ "name": "late", "startedAt": 1_700_000_000_999_i64 }));
            let early = put(early, json!({ "startedAt": 1_700_000_000_001_i64, "entrypoint": "cli" }));
            let list = async |part: Option<&str>| {
                let part = part.map(Into::into);
                let listed = list_sessions(&caller, &config_dir, part.as_ref(), &env).await.unwrap();
                listed.iter().map(js::stringify_lossless).collect::<Vec<String>>()
            };
            let listed = list(None).await;
            assert_eq!(listed.len(), 3);
            let entry = json!({ "sessionId": early, "name": "Claude Code", "agent": "claude", "cwd": root, "status": "unknown",
                "startedAt": "2023-11-14T22:13:20Z" });
            assert_eq!(listed[1], js::stringify(&entry));
            assert!(listed[0].contains("\"late\"") && listed[0].contains("2023-11-14T22:13:20Z"));
            assert!(listed[2].contains(&none) && !listed[2].contains("startedAt"));
            assert_eq!(list(Some("AT")).await, listed[..1]);
            assert_eq!(list(Some("cOdE")).await, listed[1..2]);
        }
        // As in the baseline, one row with a start time after the year 275760 is an error for the whole list.
        put(3, json!({ "startedAt": 8_640_000_000_000_001_i64 }));
        let error = list_sessions(&caller, &config_dir, None, &env).await.unwrap_err();
        assert_eq!(error.to_string(), "Invalid Date");
        inbox.close().await.unwrap();
    });
}
