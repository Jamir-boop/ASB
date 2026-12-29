//! The clients against the recorded results of 1.26.0: `tests/fixtures/ws-1.26.0.txt` (63 WebSocket cases,
//! excluding `h-protocol`) and `tests/fixtures/ipc-1.26.0.txt` (108 Desktop IPC cases).
//! Both client outputs and server-seen logs are compared against the recorded 1.26.0 fixtures.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::rc::Rc;
use std::time::{Duration, Instant};

use asb_bridge::app_server::{AppServer, AppServerError};
use asb_bridge::codex_ipc::{deliver_to_desktop, read_desktop_cwd, read_desktop_inputs, watch_desktop};
use asb_bridge::host::{DeliveryError, LatestInput, Runtime};
use asb_core::js::{self, Lossless};
use asb_core::platform::Platform;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};
use sha1::{Digest as _, Sha1};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::spawn_local;
use tokio::time::sleep;

use crate::support::{run, temporary, text};

const THREAD_ID: &str = "11111111-2222-4333-8444-555555555555";
const TURN_ID: &str = "22222222-3333-4444-8555-666666666666";
const MSG_ID: &str = "33333333-4444-4555-8666-777777777777";
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

fn load_fixture(raw: &str) -> (BTreeMap<String, Value>, BTreeMap<String, Value>) {
    let mut cases = BTreeMap::new();
    let mut server = BTreeMap::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("server: ") {
            let parsed: Map<String, Value> = serde_json::from_str(rest).expect("valid server json");
            for (k, v) in parsed {
                server.insert(k, v);
            }
        } else {
            let v: Value = serde_json::from_str(line).expect("valid case json");
            let name = v["name"].as_str().expect("case name").to_owned();
            cases.insert(name, v);
        }
    }
    (cases, server)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

// =========================================================================
// WebSocket 63 raw-byte cases (ported from ws-server.py + ws-probe.ts)
// =========================================================================

fn ws_frame(op: u8, body: &[u8], fin: bool, rsv: u8, mask: bool, override_len: Option<u64>) -> Vec<u8> {
    let n = override_len.unwrap_or(body.len() as u64);
    let mut out = Vec::with_capacity(14 + body.len());
    out.push((if fin { 0x80 } else { 0 }) | rsv | op);
    let m: u8 = if mask { 0x80 } else { 0 };
    if n < 126 {
        out.push(m | (n as u8));
    } else if n < 65536 {
        out.push(m | 126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(m | 127);
        out.extend_from_slice(&n.to_be_bytes());
    }
    if mask {
        let key = [1u8, 2, 3, 4];
        out.extend_from_slice(&key);
        for (i, b) in body.iter().enumerate() {
            out.push(b ^ key[i % 4]);
        }
    } else {
        out.extend_from_slice(body);
    }
    out
}

fn ws_reply_bytes(id: &Value, extra: Option<Map<String, Value>>) -> Vec<u8> {
    let mut obj = Map::new();
    obj.insert("id".into(), id.clone());
    match extra {
        Some(map) => {
            for (k, v) in map {
                obj.insert(k, v);
            }
        }
        None => {
            obj.insert("result".into(), json!({ "ok": 1 }));
        }
    }
    serde_json::to_vec(&Value::Object(obj)).unwrap()
}

fn ws_accept(key: &str) -> String {
    let mut sha = Sha1::new();
    sha.update(key.as_bytes());
    sha.update(WS_GUID.as_bytes());
    BASE64.encode(sha.finalize())
}

fn ws_ok_headers(key: &str, up: &str, con: &str, acc: Option<&str>, extra: &str, status: &str) -> Vec<u8> {
    let acc_val = acc.map(str::to_owned).unwrap_or_else(|| ws_accept(key));
    format!("HTTP/1.1 {status}\r\n{up}{con}Sec-WebSocket-Accept: {acc_val}\r\n{extra}\r\n").into_bytes()
}

fn ws_ok(key: &str) -> Vec<u8> {
    ws_ok_headers(key, "Upgrade: websocket\r\n", "Connection: Upgrade\r\n", None, "", "101 Switching Protocols")
}

enum ShakeReply {
    Close,
    Parts(Vec<Vec<u8>>, bool),
}

fn ws_handshake_case(name: &str, key: &str) -> Option<ShakeReply> {
    let one = |b: Vec<u8>| Some(ShakeReply::Parts(vec![b], false));
    let early_frame = || {
        let mut out = ws_ok(key);
        let body = serde_json::to_vec(&json!({ "method": "x", "params": {} })).unwrap();
        out.extend_from_slice(&ws_frame(1, &body, true, 0, false, None));
        out
    };
    match name {
        "h-200" => one(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi".to_vec()),
        "h-404" => one(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec()),
        "h-close" => Some(ShakeReply::Close),
        "h-garbage" => one(b"nonsense\r\n\r\n".to_vec()),
        "h-half" => Some(ShakeReply::Parts(vec![b"HTTP/1.1 101 Swi".to_vec()], true)),
        "h-silent" => one(Vec::new()),
        "h-no-accept" => {
            one(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n".to_vec())
        }
        "h-bad-accept" => one(ws_ok_headers(
            key,
            "Upgrade: websocket\r\n",
            "Connection: Upgrade\r\n",
            Some("AAAA"),
            "",
            "101 Switching Protocols",
        )),
        "h-no-upgrade" => one(ws_ok_headers(key, "", "Connection: Upgrade\r\n", None, "", "101 Switching Protocols")),
        "h-no-connection" => one(ws_ok_headers(key, "Upgrade: websocket\r\n", "", None, "", "101 Switching Protocols")),
        "h-bad-upgrade" => one(ws_ok_headers(
            key,
            "Upgrade: other\r\n",
            "Connection: Upgrade\r\n",
            None,
            "",
            "101 Switching Protocols",
        )),
        "h-deflate" => one(ws_ok_headers(
            key,
            "Upgrade: websocket\r\n",
            "Connection: Upgrade\r\n",
            None,
            "Sec-WebSocket-Extensions: permessage-deflate\r\n",
            "101 Switching Protocols",
        )),
        "h-lower" => one(ws_ok_headers(
            key,
            "upgrade: WebSocket\r\n",
            "connection: keep-alive, upgrade\r\n",
            None,
            "",
            "101 Switching Protocols",
        )),
        "h-early-frame" => one(early_frame()),
        "h-10" => {
            let s = String::from_utf8(ws_ok(key)).unwrap().replace("HTTP/1.1", "HTTP/1.0");
            one(s.into_bytes())
        }
        "h-bad-connection" => one(ws_ok_headers(
            key,
            "Upgrade: websocket\r\n",
            "Connection: close\r\n",
            None,
            "",
            "101 Switching Protocols",
        )),
        "h-none" => one(b"HTTP/1.1 101 Switching Protocols\r\n\r\n".to_vec()),
        "h-bad-all" => one(ws_ok_headers(
            key,
            "Upgrade: other\r\n",
            "Connection: close\r\n",
            Some("AAAA"),
            "",
            "101 Switching Protocols",
        )),
        "h-bad-upgrade-bad-accept" => one(ws_ok_headers(
            key,
            "Upgrade: other\r\n",
            "Connection: Upgrade\r\n",
            Some("AAAA"),
            "",
            "101 Switching Protocols",
        )),
        "h-bad-connection-bad-accept" => one(ws_ok_headers(
            key,
            "Upgrade: websocket\r\n",
            "Connection: close\r\n",
            Some("AAAA"),
            "",
            "101 Switching Protocols",
        )),
        "h-no-connection-bad-upgrade" => {
            one(ws_ok_headers(key, "Upgrade: other\r\n", "", None, "", "101 Switching Protocols"))
        }
        "h-empty-accept" => one(ws_ok_headers(
            key,
            "Upgrade: websocket\r\n",
            "Connection: Upgrade\r\n",
            Some(""),
            "",
            "101 Switching Protocols",
        )),
        "h-101-ok" => one(ws_ok_headers(key, "Upgrade: websocket\r\n", "Connection: Upgrade\r\n", None, "", "101 OK")),
        "h-100-first" => {
            let mut out = b"HTTP/1.1 100 Continue\r\n\r\n".to_vec();
            out.extend_from_slice(&ws_ok(key));
            one(out)
        }
        "h-big" => {
            let extra = format!("X: {}\r\n", "y".repeat(30_000));
            one(ws_ok_headers(
                key,
                "Upgrade: websocket\r\n",
                "Connection: Upgrade\r\n",
                None,
                &extra,
                "101 Switching Protocols",
            ))
        }
        "h-many" => {
            let mut extra = String::new();
            for i in 0..200 {
                extra.push_str(&format!("X{i}: y\r\n"));
            }
            one(ws_ok_headers(
                key,
                "Upgrade: websocket\r\n",
                "Connection: Upgrade\r\n",
                None,
                &extra,
                "101 Switching Protocols",
            ))
        }
        "h-drip" => {
            let full = ws_ok(key);
            let parts = full.chunks(7).map(|c| c.to_vec()).collect();
            Some(ShakeReply::Parts(parts, false))
        }
        "h-lf" => {
            let s = String::from_utf8(ws_ok(key)).unwrap().replace("\r\n", "\n");
            one(s.into_bytes())
        }
        "h-frame-split" => {
            let body = serde_json::to_vec(&json!({ "method": "x", "params": {} })).unwrap();
            let fr = ws_frame(1, &body, true, 0, false, None);
            let mut p1 = ws_ok(key);
            p1.extend_from_slice(&fr[..3]);
            let p2 = fr[3..].to_vec();
            Some(ShakeReply::Parts(vec![p1, p2], false))
        }
        _ => None,
    }
}

fn ws_after_case(name: &str, id: &Value) -> Option<(Vec<u8>, bool)> {
    let r = ws_reply_bytes(id, None);
    let map_of = |pairs: Vec<(&str, Value)>| {
        let mut m = Map::new();
        for (k, v) in pairs {
            m.insert(k.into(), v);
        }
        m
    };
    let out = match name {
        "end" => (Vec::new(), true),
        "close1000" => (ws_frame(8, &1000u16.to_be_bytes(), true, 0, false, None), false),
        "close1011" => {
            let mut b = 1011u16.to_be_bytes().to_vec();
            b.push(b'x');
            (ws_frame(8, &b, true, 0, false, None), false)
        }
        "close-empty" => (ws_frame(8, b"", true, 0, false, None), false),
        "close-len1" => (ws_frame(8, b"\x03", true, 0, false, None), false),
        "close-then-end" => (ws_frame(8, &1001u16.to_be_bytes(), true, 0, false, None), true),
        "bad-opcode" => (ws_frame(3, b"x", true, 0, false, None), false),
        "rsv" => (ws_frame(1, &r, true, 0x40, false, None), false),
        "bad-utf8" => (ws_frame(1, b"\"\xff\"", true, 0, false, None), false),
        "bad-utf8-reply" => {
            let mut b = r[..r.len() - 1].to_vec();
            b.extend_from_slice(b",\"x\":\"\xff\"}");
            (ws_frame(1, &b, true, 0, false, None), false)
        }
        "masked" => (ws_frame(1, &r, true, 0, true, None), false),
        "too-big" => {
            let mut b = ws_frame(1, b"", true, 0, false, Some(256 * 1024 * 1024 + 1));
            b.extend_from_slice(&[b'x'; 100]);
            (b, false)
        }
        "ping-no-fin" => (ws_frame(9, b"x", false, 0, false, None), false),
        "ping-long" => (ws_frame(9, &[b'x'; 126], true, 0, false, None), false),
        "continuation" => (ws_frame(0, &r, true, 0, false, None), false),
        "binary" => (ws_frame(2, &r, true, 0, false, None), false),
        "two-starts" => {
            let mut b = ws_frame(1, b"{", false, 0, false, None);
            b.extend_from_slice(&ws_frame(1, &r, true, 0, false, None));
            (b, false)
        }
        "fragments" => {
            let mut b = ws_frame(1, &r[..9], false, 0, false, None);
            b.extend_from_slice(&ws_frame(9, b"pp", true, 0, false, None));
            b.extend_from_slice(&ws_frame(0, &r[9..], true, 0, false, None));
            (b, false)
        }
        "fragments-cut" => (ws_frame(1, &r[..9], false, 0, false, None), true),
        "not-json" => (ws_frame(1, b"nope", true, 0, false, None), false),
        "empty-text" => (ws_frame(1, b"", true, 0, false, None), false),
        "bom" => {
            let mut b = b"\xef\xbb\xbf".to_vec();
            b.extend_from_slice(&r);
            (ws_frame(1, &b, true, 0, false, None), false)
        }
        "json-number" => (ws_frame(1, b"5", true, 0, false, None), false),
        "error" => (
            ws_frame(
                1,
                &ws_reply_bytes(id, Some(map_of(vec![("error", json!({ "code": 1.5, "message": "m" }))]))),
                true,
                0,
                false,
                None,
            ),
            false,
        ),
        "error-bad" => (
            ws_frame(
                1,
                &ws_reply_bytes(id, Some(map_of(vec![("error", json!({ "code": "x", "message": "m" }))]))),
                true,
                0,
                false,
                None,
            ),
            false,
        ),
        "error-null" => {
            (ws_frame(1, &ws_reply_bytes(id, Some(map_of(vec![("error", Value::Null)]))), true, 0, false, None), false)
        }
        "both" => (
            ws_frame(
                1,
                &ws_reply_bytes(
                    id,
                    Some(map_of(vec![("result", json!(1)), ("error", json!({ "code": -1, "message": "" }))])),
                ),
                true,
                0,
                false,
                None,
            ),
            false,
        ),
        "no-result" => {
            (ws_frame(1, &ws_reply_bytes(id, Some(map_of(vec![("x", json!(1))]))), true, 0, false, None), false)
        }
        "id-number-then-reply" => {
            let mut b = ws_frame(1, &ws_reply_bytes(&json!(5), None), true, 0, false, None);
            b.extend_from_slice(&ws_frame(1, &ws_reply_bytes(&Value::Null, None), true, 0, false, None));
            (b, false)
        }
        "method-empty" => (
            ws_frame(
                1,
                &ws_reply_bytes(id, Some(map_of(vec![("method", json!("")), ("result", json!(2))]))),
                true,
                0,
                false,
                None,
            ),
            false,
        ),
        "reply-then-end" => (ws_frame(1, &r, true, 0, false, None), true),
        "reply-then-close" => {
            let mut b = ws_frame(1, &r, true, 0, false, None);
            b.extend_from_slice(&ws_frame(8, &1000u16.to_be_bytes(), true, 0, false, None));
            (b, false)
        }
        "reply-then-bad" => {
            let mut b = ws_frame(1, &r, true, 0, false, None);
            b.extend_from_slice(&ws_frame(3, b"x", true, 0, false, None));
            (b, false)
        }
        _ => return None,
    };
    Some(out)
}

async fn serve_ws_case(name: String, mut con: UnixStream, seen: Rc<RefCell<BTreeMap<String, Vec<Value>>>>) {
    let record_err = |err: &std::io::Error| {
        let label = match err.kind() {
            ErrorKind::BrokenPipe => "BrokenPipeError",
            ErrorKind::ConnectionReset => "ConnectionResetError",
            _ => "OSError",
        };
        seen.borrow_mut().entry(name.clone()).or_default().push(json!(label));
    };

    let mut data = Vec::new();
    let mut tmp = [0u8; 4096];
    let sep_pos = loop {
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        match con.read(&mut tmp).await {
            Ok(0) => return,
            Ok(n) => data.extend_from_slice(&tmp[..n]),
            Err(err) => {
                record_err(&err);
                return;
            }
        }
    };
    let head = String::from_utf8_lossy(&data[..sep_pos]);
    let Some(key) = head.split("\r\n").find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case("sec-websocket-key").then(|| v.trim().to_owned())
    }) else {
        return;
    };

    if let Some(shake) = ws_handshake_case(&name, &key) {
        match shake {
            ShakeReply::Close => return,
            ShakeReply::Parts(parts, close_after_delay) => {
                for part in parts {
                    if !part.is_empty()
                        && let Err(err) = con.write_all(&part).await
                    {
                        record_err(&err);
                        return;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
                if close_after_delay {
                    sleep(Duration::from_millis(200)).await;
                    return;
                }
            }
        }
    } else if let Err(err) = con.write_all(&ws_ok(&key)).await {
        record_err(&err);
        return;
    }

    let mut buf = data[sep_pos + 4..].to_vec();
    let mut chunk = [0u8; 65_536];
    loop {
        while buf.len() < 2 {
            match con.read(&mut chunk).await {
                Ok(0) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(err) => {
                    record_err(&err);
                    return;
                }
            }
        }
        let mut n = (buf[1] & 127) as usize;
        let mut at = 2usize;
        if n == 126 {
            while buf.len() < 4 {
                match con.read(&mut chunk).await {
                    Ok(0) => return,
                    Ok(m) => buf.extend_from_slice(&chunk[..m]),
                    Err(err) => {
                        record_err(&err);
                        return;
                    }
                }
            }
            n = u16::from_be_bytes([buf[2], buf[3]]) as usize;
            at = 4;
        }
        while buf.len() < at + 4 + n {
            match con.read(&mut chunk).await {
                Ok(0) => return,
                Ok(m) => buf.extend_from_slice(&chunk[..m]),
                Err(err) => {
                    record_err(&err);
                    return;
                }
            }
        }
        let key_bytes = [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]];
        let body: Vec<u8> = buf[at + 4..at + 4 + n].iter().enumerate().map(|(i, b)| b ^ key_bytes[i % 4]).collect();
        let op = buf[0] & 15;
        buf.drain(..at + 4 + n);

        if op != 1 {
            seen.borrow_mut().entry(name.clone()).or_default().push(json!([op, hex_lower(&body)]));
            continue;
        }
        let Ok(packet): Result<Value, _> = serde_json::from_slice(&body) else {
            return;
        };
        let method = packet["method"].as_str().unwrap_or("");
        let id = &packet["id"];
        if method == "initialize" {
            let reply = ws_frame(1, &ws_reply_bytes(id, None), true, 0, false, None);
            if let Err(err) = con.write_all(&reply).await {
                record_err(&err);
                return;
            }
        } else if method == "probe" {
            if packet["params"]["step"].as_str() == Some("first")
                && let Some((out, end)) = ws_after_case(&name, id)
            {
                if !out.is_empty()
                    && let Err(err) = con.write_all(&out).await
                {
                    record_err(&err);
                    return;
                }
                if end {
                    return;
                }
            } else {
                let reply = ws_frame(1, &ws_reply_bytes(id, None), true, 0, false, None);
                if let Err(err) = con.write_all(&reply).await {
                    record_err(&err);
                    return;
                }
            }
        }
    }
}

fn shape_ws_error(err: &AppServerError, folder: &str) -> Value {
    let msg = err.to_string().replace(folder, "/tmp/probe-X");
    json!({ "message": msg, "code": err.code() })
}

#[test]
fn recorded_ws_cases_match_baseline_1_26_0() {
    run(async {
        let (expected_cases, expected_server) = load_fixture(include_str!("../fixtures/ws-1.26.0.txt"));

        // `h-protocol` is the only case intentionally skipped (Codex never sends Sec-WebSocket-Protocol).
        let mut names: Vec<String> = expected_cases.keys().filter(|k| k.as_str() != "h-protocol").cloned().collect();
        names.sort();
        assert_eq!(names.len(), 62, "expected 62 WebSocket cases (63 minus h-protocol)");

        let dir = temporary("ws-cases-");
        let folder = text(dir.path());
        let seen: Rc<RefCell<BTreeMap<String, Vec<Value>>>> = Rc::new(RefCell::new(BTreeMap::new()));
        let mut accept_handles = Vec::with_capacity(names.len());

        for name in &names {
            let sock = format!("{folder}/{name}.sock");
            let listener = UnixListener::bind(&sock).unwrap();
            fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();
            let case_name = name.clone();
            let seen_c = Rc::clone(&seen);
            accept_handles.push(spawn_local(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let cn = case_name.clone();
                    let sc = Rc::clone(&seen_c);
                    spawn_local(serve_ws_case(cn, stream, sc));
                }
            }));
        }

        let tasks: Vec<_> = names
            .iter()
            .map(|name| {
                let name = name.clone();
                let folder = folder.clone();
                spawn_local(async move {
                    let log: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
                    let log_c = Rc::clone(&log);
                    let folder_c = folder.clone();
                    let on_disc = Rc::new(move |err: AppServerError| {
                        log_c.borrow_mut().push(shape_ws_error(&err, &folder_c));
                    });
                    let server = AppServer::new(
                        &format!("{folder}/{name}.sock"),
                        Some(THREAD_ID),
                        Some(on_disc),
                        Some(1500),
                        Platform::CURRENT,
                    )
                    .unwrap();
                    let mut out = json!({ "name": name });
                    match server.connect_host().await {
                        Err(err) => out["connect"] = shape_ws_error(&err, &folder),
                        Ok(()) => {
                            for step in ["first", "second"] {
                                let start = Instant::now();
                                let res = server.request("probe", Lossless::from(json!({ "step": step }))).await;
                                out[step] = match res {
                                    Ok(v) => json!({ "ok": v.map(|x| x.to_value()) }),
                                    Err(err) => shape_ws_error(&err, &folder),
                                };
                                out[format!("{step} waited")] = json!(start.elapsed() > Duration::from_millis(1200));
                            }
                        }
                    }
                    sleep(Duration::from_millis(100)).await;
                    out["disconnects"] = Value::Array(log.borrow().clone());
                    server.close();
                    (name, out)
                })
            })
            .collect();

        let mut actual_cases = BTreeMap::new();
        for task in tasks {
            let (name, out) = task.await.unwrap();
            actual_cases.insert(name, out);
        }
        sleep(Duration::from_millis(50)).await;
        for h in accept_handles {
            h.abort();
        }

        let actual_server: BTreeMap<String, Value> =
            seen.borrow().iter().map(|(k, v)| (k.clone(), Value::Array(v.clone()))).collect();

        let mut diffs = Vec::new();
        for name in &names {
            let exp_c = expected_cases.get(name);
            let act_c = actual_cases.get(name);
            if exp_c != act_c {
                diffs.push(format!("CLIENT {name}:\n  expected: {exp_c:?}\n  actual:   {act_c:?}"));
            }
            let exp_s = expected_server.get(name);
            let act_s = actual_server.get(name);
            if exp_s != act_s {
                diffs.push(format!("SERVER {name}:\n  expected: {exp_s:?}\n  actual:   {act_s:?}"));
            }
        }
        assert!(diffs.is_empty(), "WebSocket recorded case differences ({}):\n{}", diffs.len(), diffs.join("\n"));
    });
}

// =========================================================================
// Desktop IPC 108 raw-byte cases (ported from ipc-server.py + ipc-probe.ts)
// =========================================================================

fn ipc_frame_bytes(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    out
}

fn ipc_frame_json(v: &Value) -> Vec<u8> {
    ipc_frame_bytes(js::stringify(v).as_bytes())
}

fn ipc_ok(p: &Value, result: Value, handled_by: Option<&str>) -> Vec<u8> {
    let mut obj = Map::new();
    obj.insert("type".into(), json!("response"));
    obj.insert("requestId".into(), p["requestId"].clone());
    obj.insert("resultType".into(), json!("success"));
    obj.insert("result".into(), result);
    if let Some(owner) = handled_by {
        obj.insert("handledByClientId".into(), json!(owner));
    }
    ipc_frame_json(&Value::Object(obj))
}

fn ipc_snap(kind: &str, cwd: &str, version: i64) -> Vec<u8> {
    ipc_frame_json(&json!({
        "type": "broadcast",
        "method": "thread-stream-state-changed",
        "sourceClientId": "own",
        "version": version,
        "params": {
            "conversationId": THREAD_ID,
            "change": {
                "type": "snapshot",
                "conversationState": {
                    "cwd": cwd,
                    "threadRuntimeStatus": { "type": kind },
                    "turns": [],
                    "currentPermissions": {
                        "approvalPolicy": "never",
                        "sandboxPolicy": { "type": "dangerFullAccess" }
                    }
                }
            }
        }
    }))
}

fn ipc_patch(path: &[&str], value: Value) -> Vec<u8> {
    ipc_frame_json(&json!({
        "type": "broadcast",
        "method": "thread-stream-state-changed",
        "sourceClientId": "own",
        "version": 11,
        "params": {
            "conversationId": THREAD_ID,
            "change": {
                "type": "patches",
                "patches": [{ "path": path, "value": value }]
            }
        }
    }))
}

enum IpcPart {
    Bytes(Vec<u8>),
    End,
}

fn ipc_case_parts(case_name: &str, step: &str, p: &Value) -> Option<Vec<IpcPart>> {
    let init = || ipc_ok(p, json!({ "clientId": "me" }), None);
    let owner = || ipc_ok(p, json!({ "supportsUntrustedAppInput": true }), Some("own"));
    let done = || ipc_ok(p, json!({ "result": { "turn": { "id": TURN_ID } } }), None);
    let concat = |a: Vec<u8>, b: Vec<u8>| {
        let mut out = a;
        out.extend_from_slice(&b);
        vec![IpcPart::Bytes(out)]
    };

    let parts = match (case_name, step) {
        ("init-end", "initialize") => vec![IpcPart::Bytes(init()), IpcPart::End],
        ("init-only-end", "initialize") => vec![IpcPart::End],
        ("owner-end", "thread-owner-discovery") => vec![IpcPart::Bytes(owner()), IpcPart::End],
        ("owner-only-end", "thread-owner-discovery") => vec![IpcPart::End],
        ("snap-end", "follow") => vec![IpcPart::Bytes(ipc_snap("idle", "/w", 11)), IpcPart::End],
        ("follow-end", "follow") => vec![IpcPart::End],
        ("start-end", "thread-follower-start-turn") => vec![IpcPart::End],
        ("start-done-end", "thread-follower-start-turn") => vec![IpcPart::Bytes(done()), IpcPart::End],
        ("snap-bad-snap", "follow") => concat(ipc_snap("idle", "/w", 11), ipc_snap("idle", "", 11)),
        ("snap-v12", "follow") => concat(ipc_snap("idle", "/w", 11), ipc_snap("idle", "/w", 12)),
        ("snap-zero", "follow") => concat(ipc_snap("idle", "/w", 11), vec![0, 0, 0, 0]),
        ("snap-patch", "follow") => {
            concat(ipc_snap("idle", "/w", 11), ipc_patch(&["threadRuntimeStatus"], json!({ "type": "active" })))
        }
        ("patch-snap", "follow") => {
            concat(ipc_patch(&["threadRuntimeStatus"], json!({ "type": "active" })), ipc_snap("idle", "/w", 11))
        }
        ("init-bad", "initialize") => concat(init(), ipc_frame_bytes(b"nope")),
        ("owner-bad", "thread-owner-discovery") => concat(owner(), ipc_frame_bytes(b"nope")),
        ("start-bad", "thread-follower-start-turn") => concat(done(), ipc_frame_bytes(b"nope")),
        ("no-type", "thread-owner-discovery") => vec![IpcPart::Bytes(ipc_frame_json(&json!({
            "type": "response", "requestId": p["requestId"]
        })))],
        ("refused", "thread-owner-discovery") => vec![IpcPart::Bytes(ipc_frame_json(&json!({
            "type": "response", "requestId": p["requestId"], "resultType": "error"
        })))],
        ("no-input", "thread-owner-discovery") => {
            vec![IpcPart::Bytes(ipc_ok(p, json!({ "supportsUntrustedAppInput": false }), Some("own")))]
        }
        ("no-owner", "thread-owner-discovery") => {
            vec![IpcPart::Bytes(ipc_ok(p, json!({ "supportsUntrustedAppInput": true }), None))]
        }
        ("empty-client", "initialize") => vec![IpcPart::Bytes(ipc_ok(p, json!({ "clientId": "" }), None))],
        ("broadcast-early", "initialize") => concat(
            ipc_frame_json(&json!({
                "type": "broadcast", "method": "thread-stream-state-changed", "params": 5
            })),
            init(),
        ),
        ("discovery-mid", "follow") => concat(
            ipc_frame_json(&json!({ "type": "client-discovery-request", "requestId": "d" })),
            ipc_snap("idle", "/w", 11),
        ),
        ("odd-status", "follow") => vec![IpcPart::Bytes(ipc_snap("systemError", "/w", 11))],
        ("bad-utf8", "follow") => {
            let mut body = br#"{"type":"x","v":""#.to_vec();
            body.extend_from_slice(b"\xff\xe2\x82");
            body.extend_from_slice(br#""}"#);
            concat(ipc_frame_bytes(&body), ipc_snap("idle", "/w", 11))
        }
        ("bom", "follow") => concat(ipc_frame_bytes(b"\xef\xbb\xbf{\"type\":\"x\"}"), ipc_snap("idle", "/w", 11)),
        _ => return None,
    };
    Some(parts)
}

fn ipc_default_parts(step: &str, p: &Value) -> Vec<IpcPart> {
    match step {
        "initialize" => vec![IpcPart::Bytes(ipc_ok(p, json!({ "clientId": "me" }), None))],
        "thread-owner-discovery" => {
            vec![IpcPart::Bytes(ipc_ok(p, json!({ "supportsUntrustedAppInput": true }), Some("own")))]
        }
        "follow" => vec![IpcPart::Bytes(ipc_snap("idle", "/w", 11))],
        "thread-follower-start-turn" => {
            vec![IpcPart::Bytes(ipc_ok(p, json!({ "result": { "turn": { "id": TURN_ID } } }), None))]
        }
        _ => Vec::new(),
    }
}

async fn serve_ipc_case(name: String, mut con: UnixStream, seen: Rc<RefCell<BTreeMap<String, Vec<Value>>>>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 65_536];
    let case_name = name.split('.').nth(1).unwrap().to_owned();
    let is_watch_patch = name.starts_with("watch") && name.contains("patch");
    let mut follow_count = 0usize;

    let push_log = |entry: &str| {
        seen.borrow_mut().entry(name.clone()).or_default().push(json!(entry));
    };

    loop {
        while buf.len() < 4 || buf.len() < 4 + u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize {
            match con.read(&mut chunk).await {
                Ok(0) => {
                    push_log("EOF");
                    return;
                }
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(err) => {
                    let label = match err.kind() {
                        ErrorKind::BrokenPipe => "BrokenPipeError",
                        ErrorKind::ConnectionReset => "ConnectionResetError",
                        _ => "OSError",
                    };
                    push_log(label);
                    return;
                }
            }
        }
        let n = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
        let Ok(p): Result<Value, _> = serde_json::from_slice(&buf[4..4 + n]) else {
            return;
        };
        buf.drain(..4 + n);

        let step = if p["method"].as_str() == Some("thread-stream-following-changed")
            && p["params"]["following"].as_bool() == Some(true)
        {
            "follow".to_owned()
        } else {
            p["method"].as_str().or_else(|| p["type"].as_str()).unwrap_or("").to_owned()
        };
        if step == "follow" {
            follow_count += 1;
        }
        push_log(&step);

        let parts = if is_watch_patch && follow_count > 1 {
            ipc_default_parts(&step, &p)
        } else {
            ipc_case_parts(&case_name, &step, &p).unwrap_or_else(|| ipc_default_parts(&step, &p))
        };

        for part in parts {
            match part {
                IpcPart::End => {
                    push_log("end");
                    return;
                }
                IpcPart::Bytes(bytes) => {
                    if let Err(err) = con.write_all(&bytes).await {
                        let label = match err.kind() {
                            ErrorKind::BrokenPipe => "BrokenPipeError",
                            ErrorKind::ConnectionReset => "ConnectionResetError",
                            _ => "OSError",
                        };
                        push_log(label);
                        return;
                    }
                }
            }
        }
    }
}

fn shape_ipc_error(err: &DeliveryError) -> Value {
    json!({
        "message": err.to_string(),
        "code": err.code(),
        "refused": matches!(err, DeliveryError::Refused(_))
    })
}

#[test]
fn recorded_ipc_cases_match_baseline_1_26_0() {
    run(async {
        let (expected_cases, expected_server) = load_fixture(include_str!("../fixtures/ipc-1.26.0.txt"));

        let mut names: Vec<String> = expected_cases.keys().cloned().collect();
        names.sort();
        assert_eq!(names.len(), 108, "expected 108 Desktop IPC cases");

        let dir = temporary("ipc-cases-");
        let folder = text(dir.path());
        let seen: Rc<RefCell<BTreeMap<String, Vec<Value>>>> = Rc::new(RefCell::new(BTreeMap::new()));
        let mut accept_handles = Vec::with_capacity(names.len());

        for name in &names {
            let sock = format!("{folder}/{name}.sock");
            let listener = UnixListener::bind(&sock).unwrap();
            fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();
            let case_name = name.clone();
            let seen_c = Rc::clone(&seen);
            accept_handles.push(spawn_local(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let cn = case_name.clone();
                    let sc = Rc::clone(&seen_c);
                    spawn_local(serve_ipc_case(cn, stream, sc));
                }
            }));
        }

        let tasks: Vec<_> = names
            .iter()
            .map(|name| {
                let name = name.clone();
                let folder = folder.clone();
                spawn_local(async move {
                    let path = format!("{folder}/{name}.sock");
                    let op = name.split('.').next().unwrap().to_owned();
                    let log: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
                    let start = Instant::now();
                    let result: Result<Value, DeliveryError> = match op.as_str() {
                        "deliver" => deliver_to_desktop(&path, THREAD_ID, MSG_ID, "hi")
                            .await
                            .map(|done| json!({ "status": done.status, "turnId": done.turn_id })),
                        "inputs" => read_desktop_inputs(&path, THREAD_ID, Some(1500)).await.map(|inputs| {
                            let mut map = Map::new();
                            match inputs.latest {
                                LatestInput::Unknown => {}
                                LatestInput::None => {
                                    map.insert("latest".into(), Value::Null);
                                }
                                LatestInput::Input(i) => {
                                    map.insert("latest".into(), json!({ "id": i.id, "clientId": i.client_id }));
                                }
                            }
                            let consumed: Vec<Value> = inputs
                                .consumed
                                .into_iter()
                                .map(|c| json!({ "id": c.id, "clientId": c.client_id }))
                                .collect();
                            map.insert("consumed".into(), Value::Array(consumed));
                            Value::Object(map)
                        }),
                        "cwd" => read_desktop_cwd(&path, THREAD_ID, Some(1500)).await.map(Value::from),
                        _ => {
                            let states = Rc::clone(&log);
                            let ends = Rc::clone(&log);
                            let on_state = Rc::new(move |state: Runtime| {
                                states.borrow_mut().push(json!({
                                    "status": state.status,
                                    "mode": state.mode,
                                    "approval": state.approval
                                }));
                                Ok(())
                            });
                            let on_disc = Rc::new(move || ends.borrow_mut().push(json!("disconnect")));
                            match watch_desktop(&path, THREAD_ID, on_state, on_disc).await {
                                Ok(close) => {
                                    sleep(Duration::from_millis(300)).await;
                                    log.borrow_mut().push(json!("close"));
                                    close();
                                    Ok(Value::Null)
                                }
                                Err(err) => Err(err),
                            }
                        }
                    };
                    let mut out = json!({ "name": name });
                    match result {
                        Ok(val) => {
                            if op != "watch" {
                                out["ok"] = val;
                            }
                        }
                        Err(err) => out["error"] = shape_ipc_error(&err),
                    }
                    out["waited"] = json!(start.elapsed() > Duration::from_millis(1200));
                    sleep(Duration::from_millis(400)).await;
                    if op == "watch" {
                        out["log"] = Value::Array(log.borrow().clone());
                    }
                    (name, out)
                })
            })
            .collect();

        let mut actual_cases: HashMap<String, Value> = HashMap::new();
        for task in tasks {
            let (name, out) = task.await.unwrap();
            actual_cases.insert(name, out);
        }
        sleep(Duration::from_millis(50)).await;
        for h in accept_handles {
            h.abort();
        }

        let actual_server: BTreeMap<String, Value> =
            seen.borrow().iter().map(|(k, v)| (k.clone(), Value::Array(v.clone()))).collect();

        let mut diffs = Vec::new();
        for name in &names {
            let exp_c = expected_cases.get(name);
            let act_c = actual_cases.get(name);
            if exp_c != act_c {
                diffs.push(format!("CLIENT {name}:\n  expected: {exp_c:?}\n  actual:   {act_c:?}"));
            }
            let exp_s = expected_server.get(name);
            let act_s = actual_server.get(name);
            if exp_s != act_s {
                diffs.push(format!("SERVER {name}:\n  expected: {exp_s:?}\n  actual:   {act_s:?}"));
            }
        }
        assert!(diffs.is_empty(), "Desktop IPC recorded case differences ({}):\n{}", diffs.len(), diffs.join("\n"));
    });
}
