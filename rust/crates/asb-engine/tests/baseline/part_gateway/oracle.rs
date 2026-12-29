//! The gateway against `fixtures/phone-gateway.json`, which `fixtures/make-phone-gateway.mjs` made with 1.26.0 and Node.js 24.

use std::sync::LazyLock;

use asb_core::usage::buckets::Period;
use asb_engine::http::gunzip;
use asb_engine::usage::LocalFuture;
use base64::prelude::{BASE64_STANDARD, Engine as _};

use super::*;
use crate::http::compare;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/phone-gateway.json");
    read_json(&std::env::var("ASB_PHONE_GATEWAY").unwrap_or_else(|_| default.into()))
});

fn rows(table: &str) -> &'static [Value] {
    let rows = VALUES[table].as_array().unwrap();
    assert!(!rows.is_empty(), "{table}");
    rows
}

fn pin(name: &str) -> String {
    tls::fingerprint(&identity(&[name]).chain[0])
}

/// A folder with these files, which has its own private temporary home.
fn folder_of(files: &[(&str, &Value)], tls_files: &[(&str, Vec<u8>)]) -> TempDir {
    let folder = short_folder();
    std::fs::create_dir_all(at(&folder, "asb/phone-tls")).unwrap();
    for (name, text) in files {
        if let Some(text) = text.as_str() {
            std::fs::write(at(&folder, &format!("asb/{name}")), text).unwrap();
        }
    }
    for (name, data) in tls_files {
        std::fs::write(at(&folder, &format!("asb/phone-tls/{name}")), data).unwrap();
    }
    folder
}

fn options_of(folder: &TempDir, local_port: u16) -> GatewayOptions {
    let home = folder.path().to_str().unwrap();
    GatewayOptions {
        settings_path: at(folder, "asb/phone.json"),
        tls_dir: at(folder, "asb/phone-tls"),
        platform: Platform::Linux,
        openssl: "/nonexistent/openssl".into(),
        ..GatewayOptions::new(local_port, "1.8.1", "Test PC & lab", env(&[("HOME", home)]), home)
    }
}

fn own_tls_files() -> Vec<(&'static str, Vec<u8>)> {
    let (key, certificate) = super::certificates::pem_files("gateway");
    vec![("key.pem", key.into()), ("cert.pem", certificate.into())]
}

/// The name, the mode (on Unix), and the text of each settings file.
fn files_of(folder: &TempDir, plain: impl Fn(&str) -> String) -> Value {
    let row = |name: String| {
        let file = at(folder, &format!("asb/{name}"));
        #[cfg(unix)]
        let entry = || json!([name, format!("{:o}", mode(&file)), plain(&read(&file))]);
        #[cfg(not(unix))]
        let entry = || json!([name, plain(&read(&file))]);
        asb_core::folder::is_file(&file).then(entry)
    };
    let names = asb_core::folder::read_dir_sorted(at(folder, "asb")).unwrap();
    names.into_iter().filter_map(row).collect()
}

fn wanted_files(files: &Value) -> Value {
    #[cfg(unix)]
    {
        files.clone()
    }
    #[cfg(not(unix))]
    {
        files.as_array().unwrap().iter().map(|row| json!([row[0], row[2]])).collect()
    }
}

/// A long text is its length and its hash.
fn short(data: &[u8]) -> Value {
    if data.len() > 2000 { json!([data.len(), sha256(data)]) } else { String::from_utf8_lossy(data).into() }
}

fn bytes(value: &Value) -> Vec<u8> {
    match value {
        Value::String(text) => text.clone().into_bytes(),
        Value::Array(parts) => {
            let count = parts[1].as_u64().unwrap() as usize;
            [str(&parts[0]).as_bytes(), &vec![b'x'; count], str(&parts[2]).as_bytes()].concat()
        }
        _ => Vec::new(),
    }
}

type Headers = Vec<(String, String)>;

fn find(data: &[u8], wanted: &[u8]) -> Option<usize> {
    data.windows(wanted.len()).position(|part| part == wanted)
}

/// The first line, the headers, and the length of a head.
fn head_of(data: &[u8]) -> Option<(String, Headers, usize)> {
    let end = find(data, b"\r\n\r\n")?;
    let text: String = data[..end].iter().map(|byte| char::from(*byte)).collect();
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap().to_owned();
    let headers = lines.map(|line| {
        let (name, value) = line.split_once(':').unwrap();
        (name.to_ascii_lowercase(), value.trim().to_owned())
    });
    Some((first, headers.collect(), end + 4))
}

fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers.iter().find(|(own, _)| own == name).map(|(_, value)| value.as_str())
}

struct RawReply {
    status: u16,
    headers: Headers,
    body: Vec<u8>,
}

fn reply_of(data: &[u8], is_head: bool) -> Option<RawReply> {
    let (first, mut headers, mut at) = head_of(data)?;
    let status = first.split(' ').nth(1).unwrap().parse().unwrap();
    let mut body = Vec::new();
    if !is_head && status != 304 && status != 204 {
        if header(&headers, "transfer-encoding") == Some("chunked") {
            loop {
                let line = at + find(&data[at..], b"\r\n")?;
                let size = usize::from_str_radix(std::str::from_utf8(&data[at..line]).unwrap(), 16).unwrap();
                body.extend_from_slice(data.get(line + 2..line + 2 + size)?);
                at = line + size + 4;
                if data.len() < at {
                    return None;
                }
                if size == 0 {
                    break;
                }
            }
        } else {
            let size = header(&headers, "content-length").map_or(0, |size| size.parse().unwrap());
            body = data.get(at..at + size)?.to_vec();
        }
    }
    headers.retain(|(name, _)| name != "date");
    Some(RawReply { status, headers, body })
}

/// Sends a case on its own connection, and looks if the connection takes a second request. `None` for a connection that ends with no reply.
async fn exchange(port: u16, case: &Value) -> Option<(RawReply, bool)> {
    let own = case.get("certificate").map(|name| identity(&[str(name)]));
    let connector = TlsConnector::from(tls::pinned_client(own.as_ref()).unwrap());
    let stream = TcpStream::connect((LOOPBACK, port)).await.unwrap();
    let stream = connector.connect(ServerName::try_from("asb").unwrap(), stream).await.unwrap();
    let (mut reader, mut writer) = tokio::io::split(stream);
    let data = [str(&case["head"]).as_bytes(), &bytes(&case["body"])].concat();
    // The gateway can end the connection before it has the whole body.
    let write = async {
        let _ = writer.write_all(&data).await;
        let _ = writer.flush().await;
        writer
    };
    let is_head = data.starts_with(b"HEAD ");
    let read = async {
        let mut data = Vec::new();
        loop {
            if let Some(reply) = reply_of(&data, is_head) {
                return Some(reply);
            }
            if matches!(reader.read_buf(&mut data).await, Ok(0) | Err(_)) {
                return None;
            }
        }
    };
    let (mut writer, reply) = tokio::join!(write, read);
    let reply = reply?;
    if header(&reply.headers, "connection") != Some("close") {
        let _ = writer.write_all(b"GET /second HTTP/1.1\r\nHost: a\r\n\r\n").await;
        let _ = writer.flush().await;
    }
    let is_open = matches!(reader.read(&mut [0; 1024]).await, Ok(count) if count > 0);
    Some((reply, is_open))
}

/// What the servers of a world give in this case, and what they got.
#[derive(Default)]
struct State {
    case: Value,
    got: Vec<Value>,
    calls: Vec<Lossless>,
}

type Shared = Rc<RefCell<State>>;

const DEFAULT_REPLY: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"e\"\r\nSet-Cookie: a=1\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";

async fn loopback_connection(mut stream: TcpStream, state: Shared) {
    let mut data = Vec::new();
    loop {
        if matches!(stream.read_buf(&mut data).await, Ok(0) | Err(_)) {
            return;
        }
        let Some((first, mut headers, end)) = head_of(&data) else { continue };
        let size = header(&headers, "content-length").map_or(0, |size| size.parse().unwrap());
        let Some(body) = data.get(end..end + size) else { continue };
        headers.retain(|(name, _)| name != "connection");
        let got = json!({ "first": first, "headers": headers, "body": short(body) });
        data.clear();
        let reply = {
            let mut state = state.borrow_mut();
            state.got.push(got);
            state.case.get("reply").cloned().unwrap_or(json!({ "text": DEFAULT_REPLY }))
        };
        let is_base64 = reply.get("encoding").is_some();
        let text = bytes(&reply["text"]);
        let text = if is_base64 { BASE64_STANDARD.decode(text).unwrap() } else { text };
        if stream.write_all(&text).await.is_err() || reply.get("ends").is_some() {
            let _ = stream.shutdown().await;
            return;
        }
    }
}

struct Group {
    state: Shared,
    /// All functions of 1.26.0, not only the first ones.
    is_whole: bool,
}

type Json = LocalFuture<Result<PeerReply, HttpError>>;
type Text = LocalFuture<Result<TextReply, HttpError>>;

fn text(value: impl Into<Units>) -> Lossless {
    Lossless::String(value.into())
}

fn optional(value: Option<Lossless>) -> Lossless {
    value.unwrap_or(Lossless::Null)
}

impl Group {
    fn call(&self, name: &str, args: Vec<Lossless>) -> Result<(PeerReply, String), HttpError> {
        let mut state = self.state.borrow_mut();
        state.calls.push(Lossless::Array([vec![text(name)], args].concat()));
        let answer = &state.case["answer"];
        if let Some(status) = answer["fails"].as_u64() {
            return Err(HttpError::new(if status == 0 { 500 } else { status as u16 }, "Private text."));
        }
        let status = answer["status"].as_u64().unwrap_or(200) as u16;
        let body = answer.get("body").cloned().unwrap_or(json!({ "ok": true }));
        Ok((PeerReply::new(status, body), answer["etag"].as_str().unwrap_or_default().into()))
    }

    fn json(&self, name: &str, args: Vec<Lossless>) -> Json {
        let reply = self.call(name, args).map(|(reply, _)| reply);
        Box::pin(async { reply })
    }

    fn long(&self, name: &str, args: Vec<Lossless>) -> Text {
        let reply = self.call(name, args).map(|(reply, etag)| {
            // Only the sessions have a tag.
            let etag = if name == "sessions" { etag } else { String::new() };
            TextReply { status: reply.status, etag, body: js::stringify_lossless(&reply.body) }
        });
        Box::pin(async { reply })
    }
}

impl PeerRoutes for Group {
    fn has(&self, _: OptionalRoute) -> bool {
        self.is_whole
    }
    fn is_member(&self, caller: &str) -> bool {
        caller == pin("member")
    }
    fn is_removed(&self, caller: &str) -> bool {
        caller == pin("good")
    }
    fn phones(&self) -> Vec<GroupPhone> {
        let token_hash = sha256("g".repeat(43));
        vec![GroupPhone { device_id: "abcdefabcdef".into(), name: "Shared".into(), token_hash }]
    }
    fn engines(&self) -> Vec<GroupEngine> {
        let engine = |fingerprint: String, name: &str, port, addresses: Value| GroupEngine {
            machine_id: fingerprint[..16].into(),
            name: name.into(),
            port,
            fingerprint,
            addresses: addresses.into(),
        };
        let own = json!([{ "kind": "lan", "address": "192.168.1.10" }]);
        vec![engine(pin("gateway"), "debian", 4999, own), engine("b".repeat(64), "homeLP", 4631, json!([]))]
    }
    fn seen(&self, caller: String, query: Vec<(String, String)>) -> LocalFuture<()> {
        let query = query.into_iter().map(|(name, value)| Lossless::Array(vec![text(&*name), text(&*value)]));
        let _ = self.call("seen", vec![text(&*caller), Lossless::Array(query.collect())]);
        Box::pin(async {})
    }
    fn hello(&self) -> LocalFuture<Result<Lossless, HttpError>> {
        let reply = self.call("hello", Vec::new()).map(|(reply, _)| reply.body);
        Box::pin(async { reply })
    }
    fn group(&self) -> LocalFuture<Result<Lossless, HttpError>> {
        let reply = self.call("group", Vec::new()).map(|(reply, _)| reply.body);
        Box::pin(async { reply })
    }
    fn sessions(&self, if_none_match: Option<String>) -> Text {
        self.long("sessions", vec![optional(if_none_match.map(|tag| text(&*tag)))])
    }
    fn peers(&self) -> Json {
        self.json("peers", Vec::new())
    }
    fn join(&self, value: Lossless, caller: String) -> Json {
        self.json("join", vec![value, text(&*caller)])
    }
    fn leave(&self, caller: String) -> Json {
        self.json("leave", vec![text(&*caller)])
    }
    fn deliver(&self, value: Option<Lossless>, caller: String) -> Json {
        self.json("deliver", vec![optional(value), text(&*caller)])
    }
    fn bridge(&self) -> Json {
        self.json("bridge", Vec::new())
    }
    fn activity(&self, period: Period) -> Text {
        self.long("activity", vec![text(period.name())])
    }
    fn chat(&self, request: ChatRequest) -> Json {
        let limit = request.limit.map(|limit| Lossless::Number(limit.into()));
        let before = request.before.map(|before| text(&*before));
        let (tools, board) = (Lossless::Bool(request.tools), Lossless::Bool(request.board));
        self.json("chat", vec![text(&*request.thread_id), tools, optional(before), optional(limit), board])
    }
    fn message(&self, value: Option<Lossless>, caller: String) -> Json {
        self.json("message", vec![optional(value), text(&*caller)])
    }
    fn answer(&self, value: Lossless) -> Json {
        self.json("answer", vec![value])
    }
    /// 1.26.0 gives no query to its function.
    fn package(&self, _: Vec<(String, String)>) -> Text {
        self.long("package", Vec::new())
    }
    fn update(&self, caller: String) -> Json {
        self.json("update", vec![text(&*caller)])
    }
    fn resolve_exact(&self, value: Option<Lossless>, caller: String) -> Json {
        self.json("resolveExact", vec![optional(value), text(&*caller)])
    }
    fn deliver_exact(&self, value: Option<Lossless>, caller: String) -> Json {
        self.json("deliverExact", vec![optional(value), text(&*caller)])
    }
    fn board(&self, value: Option<Lossless>, caller: String) -> Json {
        self.json("board", vec![optional(value), text(&*caller)])
    }
    fn board_pull(&self, since_ms: i64, caller: String) -> Json {
        self.json("boardPull", vec![Lossless::Number(since_ms as f64), text(&*caller)])
    }
}

/// Runs the cases of a world, and gives the name, the result, and the wanted result of each.
async fn run_world(world: &'static Value) -> Vec<(String, Value, Value)> {
    let state = Shared::default();
    let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let local_port = listener.local_addr().unwrap().port();
    let own = state.clone();
    tokio::task::spawn_local(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::task::spawn_local(loopback_connection(stream, own.clone()));
        }
    });
    let port = free_port().await;
    let phone = str(&world["phone"]).replace("\"port\":4630", &format!("\"port\":{port}"));
    let files = [
        ("phone.json", &phone.into()),
        ("phone-devices.json", &world["devices"]),
        ("phone-message.json", &world["message"]),
    ];
    let folder = folder_of(&files, &own_tls_files());
    let clock = Arc::new(AtomicI64::new(1_800_000_000_000));
    let (now, peer) = (clock.clone(), str(&world["peer"]));
    let group = Group { state: state.clone(), is_whole: peer == "whole" };
    let gateway = Gateway::new(GatewayOptions {
        now: Arc::new(move || now.load(Ordering::Relaxed)),
        json_body_limit: Duration::from_millis(world["bodyMs"].as_u64().unwrap()),
        peer: (!peer.is_empty()).then(|| Rc::new(group) as Rc<dyn PeerRoutes>),
        list_addresses: Box::new(|| Ok(on_loopback())),
        ..options_of(&folder, local_port)
    });
    let gateway = gateway.unwrap();
    gateway.start().await.unwrap();
    let plain = |text: &str| {
        text.replace(&format!("127.0.0.1:{local_port}"), "127.0.0.1:4629")
            .replace(&format!("\"port\":{port}"), "\"port\":4630")
            .replace(&format!("\"port\": {port}"), "\"port\": 4630")
    };
    let mut results = Vec::new();
    for (index, case) in world["cases"].as_array().unwrap().iter().enumerate() {
        *state.borrow_mut() = State { case: case.clone(), ..State::default() };
        clock.fetch_add(case["after"].as_i64().unwrap_or(61_000), Ordering::Relaxed);
        let reply = tokio::time::timeout(LIMIT * 2, exchange(port, case)).await.expect("a reply");
        let reply = reply.map(|(mut reply, is_open)| {
            let is_gzip = header(&reply.headers, "content-encoding") == Some("gzip");
            let body = if is_gzip { gunzip(&reply.body, 1 << 24).unwrap() } else { reply.body };
            // 1.26.0 sent a chat without gzip.
            if is_gzip && str(&case["head"]).starts_with("GET /phone/v1/threads/x/chat ") {
                reply.headers.retain(|(name, _)| !["vary", "content-encoding"].contains(&&**name));
                let length = reply.headers.iter_mut().find(|(name, _)| name == "content-length");
                length.unwrap().1 = body.len().to_string();
            }
            let body = short(plain(&String::from_utf8_lossy(&body)).as_bytes());
            json!({ "status": reply.status, "headers": reply.headers, "body": body, "open": is_open })
        });
        let state = state.take();
        let got = js::parse(&plain(&Value::from(state.got).to_string())).unwrap();
        let calls = js::stringify_lossless(&Lossless::Array(state.calls));
        let name = format!("{index} {} {} {}", str(&case["head"]), case["body"], case["reply"]);
        results.push((name, json!({ "reply": reply, "got": got, "calls": calls }), case["wanted"].clone()));
    }
    let status = plain(&js::stringify_lossless(&gateway.status().await.unwrap().to_json()));
    gateway.stop().await.unwrap();
    results.push(("status".into(), status.into(), world["status"].clone()));
    results.push(("files".into(), files_of(&folder, plain), wanted_files(&world["files"])));
    results
}

#[test]
fn phone_gateway_oracle_requests() {
    compare(local(async {
        let mut results = Vec::new();
        for world in rows("worlds") {
            results.extend(run_world(world).await);
        }
        results
    }));
}

fn listed() -> std::io::Result<Vec<PhoneAddress>> {
    let own = |index| address(&format!("192.0.2.{}", index + 1), &format!("eth{index}"), AddressKind::Lan);
    Ok((0..3).map(own).collect())
}

fn status_value(result: Result<PhoneStatus, HttpError>) -> Value {
    match result {
        Ok(status) => js::stringify_lossless(&status.to_json()).into(),
        Err(error) => json!({ "status": error.status_code, "message": error.message }),
    }
}

/// The events in their order.
#[derive(Default)]
struct Heard(RefCell<Vec<Value>>);

impl PhoneEvents for Heard {
    fn phone_revoked(&self, id: String) -> LocalFuture<()> {
        self.0.borrow_mut().push(json!(["revoked", id]));
        Box::pin(async {})
    }
    fn send_text(&self, is_on: bool) {
        self.0.borrow_mut().push(json!(["sendText", is_on]));
    }
    fn answer(&self, is_on: bool) {
        self.0.borrow_mut().push(json!(["answer", is_on]));
    }
    fn approve(&self, is_on: bool) {
        self.0.borrow_mut().push(json!(["approve", is_on]));
    }
    fn message(&self, is_on: bool) {
        self.0.borrow_mut().push(json!(["message", is_on]));
    }
}

#[test]
fn phone_gateway_oracle_names() {
    compare(local(async {
        let f = fixture(Setup::default()).await;
        let mut results = Vec::new();
        for row in rows("names") {
            let body = format!(r#"{{"code":"{}","deviceName":"{}"}}"#, f.code().await, str(&row[0]));
            let ask = Ask { method: Some("POST"), body: Some(body.into()), ..Ask::default() };
            let paired = f.ask("/phone/v1/pair", ask).await;
            let mut got = json!([row[0], paired.status, null, null]);
            if paired.status == 200 {
                let reply = paired.json();
                // The text of the file, because half of an emoji has no other form.
                let saved = read(&f.store.settings);
                let name = saved.lines().find_map(|line| line.trim_start().strip_prefix("\"name\": ")).unwrap();
                got[2] = name.trim_end_matches(',').into();
                got[3] = f.get("/phone/v1/dashboard", str(&reply["token"])).await.status.into();
                f.gateway.revoke_device(str(&reply["deviceId"])).await.unwrap();
            }
            results.push((row.to_string(), got, row.clone()));
        }
        results
    }));
}

#[test]
fn phone_gateway_oracle_settings() {
    compare(local(async {
        let mut results = Vec::new();
        for (index, row) in rows("settings").iter().enumerate() {
            let files = [
                ("phone.json", &row["phone"]),
                ("phone-devices.json", &row["devices"]),
                ("phone-message.json", &row["message"]),
            ];
            let folder = folder_of(&files, &own_tls_files());
            let heard = Rc::new(Heard::default());
            let gateway = Gateway::new(GatewayOptions {
                now: Arc::new(|| 1_800_000_000_000),
                list_addresses: Box::new(listed),
                events: heard.clone(),
                ..options_of(&folder, 4629)
            });
            let gateway = gateway.unwrap();
            for (at, step) in row["results"].as_array().unwrap().iter().enumerate() {
                let own = &step[0];
                let value = |place: usize| js::parse_lossless(str(&own[place])).unwrap();
                let result = match own[0].as_str() {
                    None => gateway.start().await,
                    Some("settings") => gateway.update_settings(value(1)).await,
                    Some("rights") => gateway.update_device_permissions(str(&own[1]), value(2)).await,
                    _ => gateway.revoke_device(str(&own[1])).await,
                };
                let got = json!([status_value(result), files_of(&folder, str::to_owned)]);
                let name = format!("{index}.{at} {} {} {} {own}", row["phone"], row["devices"], row["message"]);
                // A listener error is a Rust text: half of an emoji in an address shows as the replacement mark.
                let mut wanted = json!([step[1], wanted_files(&step[2])]);
                if let Some(status) = step[1].as_str() {
                    wanted[0] = status.replace("The phone address \\ud83d", "The phone address \u{fffd}").into();
                }
                results.push((name, got, wanted));
            }
            let rights = [Right::Answer, Right::Approve, Right::Message];
            let denials =
                ["1", "2", "3"].iter().flat_map(|id| rights.map(|right| gateway.device_denial(&id.repeat(12), right)));
            let end = json!([*heard.0.borrow(), denials.collect::<Vec<_>>()]);
            results.push((format!("{index} events and rights"), end, json!([row["heard"], row["denials"]])));
            gateway.stop().await.unwrap();
        }
        results
    }));
}

/// The status of a phone with no token at a listener that serves the certificate with this fingerprint, or `refused` when the handshake fails.
async fn hello(options: GatewayOptions, fingerprint: &str) -> Value {
    let port = free_port().await;
    let gateway = Gateway::new(GatewayOptions { list_addresses: Box::new(|| Ok(on_loopback())), ..options }).unwrap();
    let value = json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": port });
    assert!(gateway.update_settings(value.into()).await.unwrap().running);
    let security = Security::Pinned { config: tls::pinned_client(None).unwrap(), fingerprint: fingerprint.into() };
    let target = Target { host: LOOPBACK.into(), port: port.into(), security };
    let limits = Limits { total: Some(LIMIT), ..Limits::default() };
    let call = Call { method: "GET", path: "/phone/v1/hello".into(), headers: Vec::new(), body: None, limits };
    let reply = send(&target, call).await;
    gateway.stop().await.unwrap();
    reply.map_or(json!("refused"), |reply| json!(reply.status))
}

#[test]
fn phone_gateway_oracle_certificate_files() {
    compare(local(async {
        let mut results = Vec::new();
        let phone =
            json!({ "schema": 2, "enabled": true, "bindAddresses": ["192.0.2.1"], "port": 4630, "devices": [] });
        for (index, row) in rows("identities").iter().enumerate() {
            let files = row["files"].as_object().unwrap().iter();
            let files: Vec<_> =
                files.map(|(name, data)| (&**name, BASE64_STANDARD.decode(str(data)).unwrap())).collect();
            let folder = folder_of(&[("phone.json", &phone.to_string().into())], &files);
            let is_windows = row["isWindows"] == json!(true);
            let options = || GatewayOptions {
                list_addresses: Box::new(listed),
                platform: if is_windows { Platform::Windows } else { Platform::Linux },
                run: Arc::new(|_, _, _| panic!("no program runs")),
                ..options_of(&folder, 4629)
            };
            let gateway = Gateway::new(options()).unwrap();
            let started = gateway.start().await.err().map(|error| error.message);
            let status = gateway.status().await.unwrap();
            let credentials = gateway.credentials().await;
            let key = gateway.reader_positions_key().await;
            let key = key.map(|key| key.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
            let identity = gateway.identity().await;
            gateway.stop().await.unwrap();
            let answer = match started {
                None if !status.fingerprint.is_empty() => hello(options(), &status.fingerprint).await,
                _ => Value::Null,
            };
            let chain = match credentials.as_ref().map(Credentials::identity) {
                Ok(Ok(own)) if is_windows && answer == json!(401) => {
                    own.chain.iter().map(|der| tls::fingerprint(der)).collect()
                }
                _ => Value::Null,
            };
            // No other side takes a key with a changed number, so the group gets none.
            let has_identity = credentials.as_ref().is_ok_and(|own| own.identity().is_ok());
            assert!(!has_identity || answer != json!("refused"), "{index} {}", row["name"]);
            let credentials = credentials.err().map(|error| error.message);
            let got = json!([started, status.error, status.fingerprint, credentials, identity, key, answer, chain]);
            let names = ["started", "error", "fingerprint", "credentials", "identity", "readerKey", "answer", "chain"];
            results.push((format!("{index} {}", str(&row["name"])), got, names.map(|name| row[name].clone()).into()));
            for (name, data) in &files {
                assert_eq!(std::fs::read(at(&folder, &format!("asb/phone-tls/{name}"))).unwrap(), *data);
            }
        }
        results
    }));
}

#[test]
fn phone_gateway_oracle_addresses() {
    let kinds = [AddressKind::Lan, AddressKind::ZeroTier, AddressKind::Tailscale];
    compare(rows("remotes").iter().map(|row| {
        let got = kinds.map(|kind| is_allowed_remote(str(&row[0]), kind));
        (row.to_string(), json!(got), json!([row[1], row[2], row[3]]))
    }));
    compare(rows("kinds").iter().map(|row| {
        let kind = address_kind(str(&row[0]), str(&row[1]));
        (row.to_string(), json!(kind.map_or("", AddressKind::name)), row[2].clone())
    }));
    compare(rows("lists").iter().map(|row| {
        let interfaces = row[0].as_array().unwrap().iter().flat_map(|entry| {
            let own = entry[1].as_array().unwrap().iter();
            own.map(|item| InterfaceAddress { interface: str(&entry[0]).into(), address: str(item).parse().unwrap() })
        });
        let found = phone_addresses(&interfaces.collect::<Vec<_>>())
            .into_iter()
            .map(|item| json!({ "address": item.address, "interface": item.interface, "kind": item.kind.name() }));
        (row.to_string(), found.collect(), row[1].clone())
    }));
}
