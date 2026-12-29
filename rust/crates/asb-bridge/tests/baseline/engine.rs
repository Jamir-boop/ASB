//! `bridge/test/engine.test.ts`, and more replies of a made-up engine.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use asb_bridge::engine_client::{
    EngineRequest, EngineRuntime, ListedReference, engine_request, engine_runtime, list_references, remote_peers,
};
use asb_core::platform::Platform;
use asb_core::process::random_uuid;
use serde_json::{Value, json};

use crate::support::{ENGINE_TOKEN, Reply, env, fake_engine, make_dir, run, temporary, text, write};

fn good() -> (EngineRuntime, Value) {
    let runtime = EngineRuntime { pid: std::process::id(), port: 4659, source_token: ENGINE_TOKEN.into() };
    let value = json!({ "pid": runtime.pid, "port": 4659, "schema": 1, "sourceToken": ENGINE_TOKEN });
    (runtime, value)
}

fn with(value: &Value, key: &str, change: Value) -> Value {
    let mut value = value.clone();
    value[key] = change;
    value
}

#[cfg(unix)]
#[test]
fn the_engine_runtime_needs_a_private_folder_a_0600_file_with_exactly_its_keys_and_a_live_pid() {
    use asb_core::safe_file::set_mode;
    let root = temporary("asb-engine-runtime-");
    let root = text(root.path());
    let env = env(&[("XDG_RUNTIME_DIR", &root)]);
    let (folder, file) = (format!("{root}/asb"), format!("{root}/asb/service.json"));
    let read = || engine_runtime(&env, Platform::Linux);
    let (runtime, good) = good();
    assert_eq!(read(), None);
    make_dir(&folder);
    assert_eq!(read(), None);
    write(&file, &good);
    assert_eq!(read(), Some(runtime.clone()));
    set_mode(&file, 0o644).unwrap();
    assert_eq!(read(), None);
    for value in [
        with(&good, "extra", json!(1)),
        with(&good, "schema", json!(2)),
        with(&good, "port", json!(0)),
        with(&good, "sourceToken", json!("E".repeat(64))),
        with(&good, "pid", json!(2_147_483_647)),
        with(&good, "pid", json!(-1)),
        json!("not an object"),
    ] {
        write(&file, &value);
        assert_eq!(read(), None, "{value}");
    }
    std::fs::write(&file, "{").unwrap();
    assert_eq!(read(), None);
    write(&file, &good);
    set_mode(&folder, 0o755).unwrap();
    assert_eq!(read(), None);
    set_mode(&folder, 0o700).unwrap();
    assert_eq!(read(), Some(runtime));
    // A link is no own file, and neither is a folder.
    std::fs::rename(&file, format!("{root}/real.json")).unwrap();
    std::os::unix::fs::symlink(format!("{root}/real.json"), &file).unwrap();
    assert_eq!(read(), None);
}

#[cfg(unix)]
#[test]
fn without_a_valid_runtime_folder_the_engine_runtime_is_in_the_state_folder() {
    use asb_core::safe_file::set_mode;
    let root = temporary("asb-engine-state-");
    let root = text(root.path());
    let (runtime, good) = good();
    let put = |folder: &str| {
        make_dir(folder);
        write(&format!("{folder}/service.json"), &good);
    };
    let runtime_dir = format!("{root}/runtime");
    make_dir(&runtime_dir);
    let state = format!("{root}/state");
    let own = env(&[("XDG_RUNTIME_DIR", &runtime_dir), ("XDG_STATE_HOME", &state)]);
    let read = || engine_runtime(&own, Platform::Linux);
    assert_eq!(read(), None);
    put(&format!("{state}/asb/run"));
    assert_eq!(read(), Some(runtime.clone()));
    // A runtime folder that fails a check gives the next one; a good one comes first.
    let first = format!("{runtime_dir}/asb/service.json");
    put(&format!("{runtime_dir}/asb"));
    set_mode(&first, 0o644).unwrap();
    assert_eq!(read(), Some(runtime.clone()));
    write(&first, &with(&good, "port", json!(4660)));
    assert_eq!(read(), Some(EngineRuntime { port: 4660, ..runtime.clone() }));
    std::fs::remove_dir_all(format!("{runtime_dir}/asb")).unwrap();
    set_mode(format!("{state}/asb/run"), 0o755).unwrap();
    assert_eq!(read(), None);
    // A relative XDG_STATE_HOME gives HOME/.local/state.
    put(&format!("{root}/.local/state/asb/run"));
    let home = |home| env(&[("XDG_RUNTIME_DIR", &runtime_dir), ("XDG_STATE_HOME", "relative"), ("HOME", home)]);
    assert_eq!(engine_runtime(&home(&root), Platform::Linux), Some(runtime));
    assert_eq!(engine_runtime(&home("relative"), Platform::Linux), None);
}

#[test]
fn on_windows_the_engine_runtime_is_in_localappdata_and_macos_has_none() {
    let root = temporary("asb-engine-windows-");
    let root = text(root.path());
    let own = env(&[("LOCALAPPDATA", &root)]);
    let file = asb_core::path::join(&[&root, "asb", "run", "service.json"]);
    let (runtime, good) = good();
    let read = || engine_runtime(&own, Platform::Windows);
    assert_eq!(read(), None);
    std::fs::create_dir_all(asb_core::path::dirname(&file)).unwrap();
    write(&file, &good);
    assert_eq!(read(), Some(runtime));
    for other in [env(&[]), env(&[("LOCALAPPDATA", "relative")]), env(&[("LOCALAPPDATA", "")])] {
        assert_eq!(engine_runtime(&other, Platform::Windows), None);
    }
    let both = env(&[("LOCALAPPDATA", &root), ("XDG_RUNTIME_DIR", &root)]);
    assert_eq!(engine_runtime(&both, Platform::MacOs), None);
    for value in [with(&good, "extra", json!(1)), with(&good, "pid", json!(2_147_483_646))] {
        write(&file, &value);
        assert_eq!(read(), None);
    }
}

fn own_runtime(port: u16) -> EngineRuntime {
    EngineRuntime { port, ..good().0 }
}

const GET: &str = "/api/relay/homes";

#[test]
fn engine_requests_send_the_source_token_the_local_host_origin_and_json_on_post_and_refuse_other_replies() {
    run(async {
        let root = temporary("asb-engine-request-");
        let answer = Rc::new(RefCell::new(Reply::Json(json!({ "peers": [] }))));
        let next = Rc::clone(&answer);
        let engine = fake_engine(&text(root.path()), move |_| next.borrow().clone()).await;
        let runtime = own_runtime(engine.port);
        let get = |timeout| engine_request(&runtime, GET, EngineRequest { timeout, ..EngineRequest::default() });
        assert_eq!(get(None).await.unwrap().to_value(), json!({ "peers": [] }));
        let body = asb_core::js::parse_lossless(r#"{"a":"\ud83d😀"}"#).unwrap();
        let post = EngineRequest { is_post: true, body: Some(&body), ..EngineRequest::default() };
        engine_request(&runtime, "/api/relay/send", post).await.unwrap();
        engine_request(&runtime, GET, EngineRequest { body: None, ..post }).await.unwrap();
        let host = format!("127.0.0.1:{}", engine.port);
        let origin = format!("http://{host}");
        let common = [
            ("x-asb-source-token", ENGINE_TOKEN),
            ("connection", "keep-alive"),
            ("user-agent", "Bun/1.4.2"),
            ("accept", "*/*"),
            ("host", &host),
            ("accept-encoding", "gzip, deflate, br, zstd"),
        ];
        let post = [("content-type", "application/json"), ("origin", &*origin)];
        let length = asb_core::js::stringify_lossless(&body).len().to_string();
        let wanted = [
            ("GET", common.to_vec(), ""),
            ("POST", [&post[..], &common, &[("content-length", &length)]].concat(), "{\"a\":\"\\ud83d😀\"}"),
            ("POST", [&post[..], &common, &[("content-length", "0")]].concat(), ""),
        ];
        for (call, (method, headers, body)) in engine.calls.borrow().iter().zip(wanted) {
            let got: Vec<(&str, &str)> = call.headers.iter().map(|(name, value)| (&**name, &**value)).collect();
            assert_eq!((&*call.method, got, &*call.body), (method, headers, body));
        }
        let error = async |reply| {
            answer.replace(reply);
            get(Some(Duration::from_millis(300))).await.unwrap_err().to_string()
        };
        let head = |head: &str, body: &str| Reply::Raw(format!("HTTP/1.1 {head}\r\n\r\n{body}").into_bytes());
        let cut = "The socket connection was closed unexpectedly. For more information, pass `verbose: true` in the second argument to fetch()";
        let late = "The operation timed out.";
        for (reply, wanted) in [
            (Reply::Status(403), "The ASB engine answered HTTP 403"),
            (Reply::Status(201), "The ASB engine answered HTTP 201"),
            (Reply::Status(304), "The ASB engine answered HTTP 304"),
            (Reply::Late(2000, json!({})), late),
            (Reply::Never, late),
            (head("200 OK\r\nContent-Length: 10", "{}"), cut),
            (head("200 OK\r\nTransfer-Encoding: chunked", "2\r\n{"), cut),
            (Reply::Raw(b"HTTP/1.1 200 OK\r\n".to_vec()), cut),
            (Reply::Raw(Vec::new()), cut),
            (head("200 OK\r\nContent-Length: 0", ""), "JSON Parse error: Unexpected EOF"),
            (head("200 OK", "no"), "JSON Parse error: Unexpected identifier \"no\""),
            (head("200 OK", &"x".repeat(1024 * 1024 + 1)), "The ASB engine reply is too large"),
        ] {
            assert_eq!(error(reply).await, wanted);
        }
        let redirect = error(head("302 Found\r\nLocation: http://127.0.0.1:1/", "")).await;
        assert!(redirect.starts_with(&format!("UnexpectedRedirect fetching \"{origin}{GET}\".")), "{redirect}");
        answer.replace(head("200 OK\r\nTransfer-Encoding: chunked", "4;x=1\r\n\u{feff}{\r\n1\r\n}\r\n0\r\n\r\n"));
        assert_eq!(get(None).await.unwrap().to_value(), json!({}));
        let gone = own_runtime(1);
        // Windows itself would try for 2 s.
        let start = Instant::now();
        let refused = engine_request(&gone, GET, EngineRequest::default()).await.unwrap_err().to_string();
        assert_eq!(refused, "Unable to connect. Is the computer able to access the url?");
        assert!(start.elapsed() < Duration::from_millis(1500), "{:?}", start.elapsed());
        let id = random_uuid();
        let peer = json!({ "machineId": "b".repeat(16), "machineName": "beta", "online": true, "sessionId": id, "name": "task",
            "agent": "codex", "status": "idle", "remoteControl": false });
        let mut peers = vec![
            peer.clone(),
            with(&peer, "online", json!(false)),
            with(&peer, "machineName", json!("")),
            with(&peer, "agent", json!("opencode")),
            with(&peer, "status", json!("s".repeat(33))),
        ];
        peers.extend(vec![peer; 300]);
        answer.replace(Reply::Json(json!({ "peers": peers })));
        let listed = remote_peers(&runtime).await.unwrap();
        assert_eq!(listed.len(), 256);
        assert_eq!((&*listed[0].machine_id, &*listed[0].session_id), (&*"b".repeat(16), &*id));
        answer.replace(Reply::Json(json!({ "peers": 1 })));
        let wanted = "[\n  {\n    \"expected\": \"array\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"peers\"\n    ],\n    \"message\": \"Invalid input: expected array, received number\"\n  }\n]";
        assert_eq!(remote_peers(&runtime).await.unwrap_err().to_string(), wanted);
    });
}

#[test]
fn list_references_posts_the_caller_and_keeps_only_valid_items() {
    run(async {
        let root = temporary("asb-engine-references-");
        let answer = Rc::new(RefCell::new(Reply::Status(500)));
        let next = Rc::clone(&answer);
        let engine = fake_engine(&text(root.path()), move |_| next.borrow().clone()).await;
        let runtime = own_runtime(engine.port);
        let (local, remote, caller, machine) = (random_uuid(), random_uuid(), random_uuid(), "b".repeat(16));
        let reference = format!("asb:1/{}/codex/{}/codex:{local}", "a".repeat(16), "ab".repeat(16));
        let reply = |local: Value, remote: Value| json!({ "apiVersion": 1, "ok": true, "pid": std::process::id(), "local": local, "remote": remote });
        let good = reply(
            json!([{ "sessionId": local, "reference": reference }]),
            json!([{ "machineId": machine, "sessionId": remote, "referenceUnavailable": "old-peer" }]),
        );
        let ask = async |reply: Reply| {
            answer.replace(reply);
            list_references(&runtime, &caller, "/synthetic/claude").await
        };
        let found = ask(Reply::Json(good.clone())).await;
        let full = |reference: &str| ListedReference::Reference { reference: reference.into(), full_reference: None };
        let wanted = [
            (local.clone(), full(&reference)),
            (format!("{machine}:{remote}"), ListedReference::Unavailable("old-peer".into())),
        ];
        assert_eq!(found, wanted.into_iter().collect::<indexmap::IndexMap<_, _>>());
        {
            let calls = engine.calls.borrow();
            assert_eq!((&*calls[0].method, &*calls[0].route), ("POST", "/api/agent/list-references"));
            let pipe_proof = if cfg!(windows) { ",\"pipeProof\":true" } else { "" };
            let body = format!(
                r#"{{"caller":{{"runtimeSessionId":"{caller}","configDir":"/synthetic/claude"}},"hostCheck":true,"compact":true{pipe_proof}}}"#
            );
            assert_eq!(calls[0].body, body);
        }
        let mut no_local = good.clone();
        no_local.as_object_mut().unwrap().remove("local");
        for value in [
            Reply::Json(with(&good, "pid", json!(std::process::id() + 1))),
            Reply::Json(json!({ "apiVersion": 1, "ok": false, "code": "caller-unregistered", "message": "x." })),
            Reply::Json(with(&good, "extra", json!(1))),
            Reply::Json(with(&good, "apiVersion", json!(2))),
            Reply::Json(no_local),
            Reply::Status(500),
            Reply::Raw(b"HTTP/1.1 200 OK\r\n\r\n{".to_vec()),
        ] {
            assert!(ask(value).await.is_empty());
        }
        let bad = reply(
            json!([{ "sessionId": local, "reference": reference, "extra": 1 }, { "sessionId": local, "reference": reference, "referenceUnavailable": "x" },
                { "sessionId": local }, { "sessionId": local, "reference": "asb:1/a b" }, { "sessionId": local, "reference": format!("asb:{}", "x".repeat(381)) },
                { "sessionId": local, "reference": "codex/x" }, { "sessionId": local, "referenceUnavailable": "Not-Found" },
                { "sessionId": local, "referenceUnavailable": "x".repeat(65) }, { "sessionId": "x", "reference": reference },
                { "sessionId": local, "machineId": machine, "reference": reference }, 7, null]),
            json!([{ "sessionId": remote, "reference": reference }, { "machineId": "B".repeat(16), "sessionId": remote, "reference": reference },
                { "machineId": machine, "sessionId": remote, "reference": reference, "extra": 1 }]),
        );
        assert!(ask(Reply::Json(bad)).await.is_empty());
        let limits = json!([{ "sessionId": local, "reference": format!("asb:{}", "x".repeat(380)) },
            { "sessionId": remote, "referenceUnavailable": "x".repeat(64) }]);
        assert_eq!(ask(Reply::Json(reply(limits, json!([])))).await.len(), 2);
        // Only the first 256 items of each list count.
        let ids: Vec<String> = (0..300).map(|_| random_uuid()).collect();
        let locals: Vec<Value> =
            ids.iter().map(|id| json!({ "sessionId": id, "referenceUnavailable": "not-live" })).collect();
        let remotes: Vec<Value> = ids
            .iter()
            .map(|id| json!({ "machineId": machine, "sessionId": id, "referenceUnavailable": "not-found" }))
            .collect();
        assert_eq!(ask(Reply::Json(reply(json!(locals), json!(remotes)))).await.len(), 512);
    });
}
