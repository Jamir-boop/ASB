//! The phone gateway, with a made-up loopback server and a
//! made-up machine group.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::platform::{Env, Platform};
use asb_engine::HttpError;
use asb_engine::gateway::*;
use asb_engine::http::{
    Bytes, Call, ClientError, IncomingReply, Limits, Reply, Request, Response, Security, Server, ServerSettings,
    Target, send, tls,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;

use crate::http::{end_listener, free_port, identity, local, str};
use crate::support::{at, env, short_folder};

mod certificates;
mod files;
mod listeners;
mod peers;
mod phones;
mod proxying;
mod settings;
mod switches;
mod times;

const LOOPBACK: &str = "127.0.0.1";
const LIMIT: Duration = Duration::from_secs(10);

fn sha256(text: impl AsRef<[u8]>) -> String {
    Sha256::digest(text).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read(file: &str) -> String {
    std::fs::read_to_string(file).unwrap()
}

fn read_json(file: &str) -> Value {
    js::parse(&read(file)).unwrap()
}

#[cfg(unix)]
fn mode(file: &str) -> u32 {
    std::fs::metadata(file).unwrap().permissions().mode() & 0o777
}

fn exists(file: &str) -> bool {
    std::fs::symlink_metadata(file).is_ok()
}

/// A made-up home with the paths of the gateway in it.
struct Store {
    folder: TempDir,
    env: Env,
    home: String,
    settings: String,
    tls: String,
}

fn store() -> Store {
    let folder = short_folder();
    let home = folder.path().to_str().unwrap().to_owned();
    let env = env(&[
        ("HOME", &home),
        ("XDG_CONFIG_HOME", &at(&folder, "config")),
        ("XDG_STATE_HOME", &at(&folder, "state")),
        ("XDG_RUNTIME_DIR", &at(&folder, "runtime")),
        ("PATH", "/usr/bin:/bin"),
    ]);
    let settings = phone_settings_path(&env, Platform::Linux, &home);
    let tls = phone_tls_dir(&env, Platform::Linux, &home);
    Store { folder, env, home, settings, tls }
}

impl Store {
    fn write_settings(&self, value: &Value) {
        self.write_settings_text(&value.to_string());
    }

    fn write_settings_text(&self, text: &str) {
        std::fs::create_dir_all(at(&self.folder, "config/asb")).unwrap();
        std::fs::write(&self.settings, text).unwrap();
    }

    fn next_to_settings(&self, name: &str) -> String {
        at(&self.folder, &format!("config/asb/{name}"))
    }

    /// The settings of a gateway with no address and a port that nothing uses.
    fn options(&self) -> GatewayOptions {
        GatewayOptions {
            settings_path: self.settings.clone(),
            tls_dir: self.tls.clone(),
            platform: Platform::Linux,
            list_addresses: Box::new(|| Ok(Vec::new())),
            ..GatewayOptions::new(12345, "1.8.1", "Test PC & lab", self.env.clone(), &self.home)
        }
    }

    fn gateway(&self) -> Gateway {
        Gateway::new(self.options()).unwrap()
    }
}

/// `phone.json` of schema 2 with other values.
fn saved(extra: Value) -> Value {
    let mut value = json!({ "schema": 2, "enabled": false, "bindAddresses": [], "port": 4630, "devices": [] });
    value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    value
}

fn device(id: &str, name: &str, token: &str) -> Value {
    json!({ "id": id, "name": name, "tokenSha256": sha256(token), "createdAtMs": 1, "lastSeenAtMs": 0 })
}

fn address(address: &str, interface: &str, kind: AddressKind) -> PhoneAddress {
    PhoneAddress { address: address.into(), interface: interface.into(), kind }
}

fn on_loopback() -> Vec<PhoneAddress> {
    vec![address(LOOPBACK, "lo", AddressKind::Lan)]
}

/// An address list that a test can change.
type Listed = Rc<RefCell<Vec<PhoneAddress>>>;

fn list(listed: &Listed) -> ListAddresses {
    let listed = listed.clone();
    Box::new(move || Ok(listed.borrow().clone()))
}

/// What the made-up loopback server got.
#[derive(Clone, Debug)]
struct Record {
    method: String,
    url: String,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Record {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| *key == name).map(|(_, value)| value.as_str())
    }

    fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }
}

const SEEN_HEADERS: [&str; 14] = [
    "host",
    "origin",
    "content-type",
    "content-length",
    "authorization",
    "cookie",
    "accept-encoding",
    "if-none-match",
    "sec-fetch-site",
    "x-asb-source-token",
    "x-asb-file-name",
    "x-asb-phone-device-id",
    "x-asb-phone-device-name",
    "x-other",
];

type Answer = Rc<dyn Fn(Record, Response) -> Pin<Box<dyn Future<Output = ()>>>>;

/// A loopback server that gives this reply at once.
fn answer(reply: impl Fn(&Record) -> Reply + 'static) -> Answer {
    Rc::new(move |record, response| {
        let reply = reply(&record);
        Box::pin(async move {
            response.send(reply).done().await;
        })
    })
}

fn json_answer(text: &str) -> Answer {
    let text = text.to_owned();
    answer(move |_| Reply::new(200).header("content-type", "application/json").sized(text.clone()))
}

/// What a test wants from its gateway.
struct Setup {
    /// Turn on phone access on `127.0.0.1`.
    enabled: bool,
    /// An install that saved its switches as off: its file has none of them.
    saved_off: bool,
    answer: Answer,
    change: Box<dyn FnOnce(&mut GatewayOptions)>,
}

impl Default for Setup {
    fn default() -> Self {
        Self { enabled: true, saved_off: false, answer: json_answer(r#"{"ok":true}"#), change: Box::new(|_| ()) }
    }
}

struct Fixture {
    store: Store,
    gateway: Gateway,
    records: Rc<RefCell<Vec<Record>>>,
    loopback: Server,
    clock: Arc<AtomicI64>,
    port: Cell<u16>,
}

async fn fixture(setup: Setup) -> Fixture {
    let store = store();
    let records = Rc::new(RefCell::new(Vec::new()));
    let seen = records.clone();
    let answer = setup.answer;
    let loopback = Server::listen((std::net::Ipv4Addr::LOCALHOST, 0).into(), ServerSettings::LOOPBACK, None, {
        move |mut request: Request, response| {
            let (seen, answer) = (seen.clone(), answer.clone());
            async move {
                let body = request.body.bytes(usize::MAX).await.unwrap_or_default();
                let headers = SEEN_HEADERS.into_iter().filter_map(|name| Some((name, request.header(name)?)));
                let record = Record {
                    method: request.method.clone(),
                    url: request.target.clone(),
                    headers: headers.collect(),
                    body,
                };
                seen.borrow_mut().push(record.clone());
                answer(record, response).await;
            }
        }
    });
    let loopback = loopback.await.unwrap();
    if setup.saved_off {
        store.write_settings(&saved(json!({ "sendText": false, "answer": false, "approve": false })));
        std::fs::write(store.next_to_settings("phone-message.json"), r#"{"schema":1,"message":false}"#).unwrap();
    }
    let clock = Arc::new(AtomicI64::new(1_000_000));
    let now = clock.clone();
    let mut options = GatewayOptions {
        local_port: loopback.address().port(),
        now: Arc::new(move || now.load(Ordering::Relaxed)),
        list_addresses: Box::new(|| Ok(on_loopback())),
        ..store.options()
    };
    (setup.change)(&mut options);
    if !options.platform.is_windows() {
        store.give_certificate();
    }
    let gateway = Gateway::new(options).unwrap();
    gateway.start().await.unwrap();
    let fixture = Fixture { store, gateway, records, loopback, clock, port: Cell::new(free_port().await) };
    if setup.enabled {
        let status = fixture.enable(json!({})).await;
        assert!(status.running, "{}", status.error);
    }
    fixture
}

/// A request to the gateway. The names of the headers are in lower case.
#[derive(Default)]
struct Ask<'a> {
    method: Option<&'static str>,
    token: Option<&'a str>,
    body: Option<Vec<u8>>,
    headers: Vec<(&'static str, String)>,
    host: Option<&'a str>,
    /// The name of a client certificate in `http.json`.
    member: Option<&'a str>,
}

struct Got {
    status: u16,
    reply: IncomingReply,
    raw: Vec<u8>,
}

impl Got {
    fn header(&self, name: &str) -> Option<String> {
        self.reply.header(name)
    }

    fn text(&self) -> String {
        String::from_utf8(self.raw.clone()).unwrap()
    }

    fn json(&self) -> Value {
        js::parse(&self.text()).unwrap_or(Value::Null)
    }

    fn unzipped(&self) -> String {
        let bytes = asb_engine::http::gunzip(&self.raw, 1 << 24).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    fn both(&self) -> (u16, Value) {
        (self.status, self.json())
    }
}

fn error(status: u16, text: &str) -> (u16, Value) {
    (status, json!({ "error": text }))
}

fn no_route() -> (u16, Value) {
    error(404, "Route is not available.")
}

fn body_of(value: impl Into<Value>) -> Option<Vec<u8>> {
    Some(value.into().to_string().into_bytes())
}

impl Fixture {
    /// Saves the settings with phone access on `127.0.0.1`, on another port when something took this one.
    async fn enable(&self, extra: Value) -> PhoneStatus {
        for _ in 0..5 {
            let status = self.save(extra.clone()).await.unwrap();
            if status.running || status.error != format!("Port {} is in use.", self.port.get()) {
                return status;
            }
            self.port.set(free_port().await);
        }
        panic!("no free port");
    }

    async fn save(&self, extra: Value) -> Result<PhoneStatus, HttpError> {
        let mut value = json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": self.port.get() });
        value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.gateway.update_settings(value.into()).await
    }

    async fn refused(&self, extra: Value) -> (u16, String) {
        let error = self.save(extra).await.unwrap_err();
        (error.status_code, error.message)
    }

    async fn try_ask(&self, path: &str, ask: Ask<'_>) -> Result<Got, ClientError> {
        let fingerprint = self.gateway.status().await.unwrap().fingerprint;
        let own = ask.member.map(|name| identity(&[name]));
        let security = Security::Pinned { config: tls::pinned_client(own.as_ref()).unwrap(), fingerprint };
        let target = Target { host: ask.host.unwrap_or(LOOPBACK).into(), port: self.port.get().into(), security };
        let mut headers = ask.headers;
        headers.extend(ask.token.map(|token| ("authorization", format!("Bearer {token}"))));
        let limits = Limits { total: Some(LIMIT), ..Limits::default() };
        let (method, body) = (ask.method.unwrap_or("GET"), ask.body.map(Bytes::from));
        let mut reply = send(&target, Call { method, path: path.into(), headers, body, limits }).await?;
        let raw = reply.bytes(usize::MAX).await?;
        Ok(Got { status: reply.status, reply, raw })
    }

    async fn ask(&self, path: &str, ask: Ask<'_>) -> Got {
        self.try_ask(path, ask).await.unwrap_or_else(|error| panic!("{path}: {error:?}"))
    }

    async fn get(&self, path: &str, token: &str) -> Got {
        self.ask(path, Ask { token: Some(token), ..Ask::default() }).await
    }

    async fn get_with(&self, path: &str, token: &str, headers: &[(&'static str, &str)]) -> Got {
        let headers = headers.iter().map(|(name, value)| (*name, (*value).to_owned())).collect();
        self.ask(path, Ask { token: Some(token), headers, ..Ask::default() }).await
    }

    async fn post(&self, path: &str, token: &str, body: impl Into<Vec<u8>>) -> Got {
        self.ask(path, Ask { method: Some("POST"), token: Some(token), body: Some(body.into()), ..Ask::default() })
            .await
    }

    async fn post_json(&self, path: &str, token: &str, body: Value) -> Got {
        self.post(path, token, body.to_string()).await
    }

    /// The code of a new pairing link.
    async fn code(&self) -> String {
        link_value(&self.gateway.create_pairing().await.unwrap().uri, "c")
    }

    async fn pair_with(&self, code: &str, name: &str) -> Got {
        let body = body_of(json!({ "code": code, "deviceName": name }));
        self.ask("/phone/v1/pair", Ask { method: Some("POST"), body, ..Ask::default() }).await
    }

    /// The device ID and the token of a new phone.
    async fn pair(&self, name: &str) -> (String, String) {
        let reply = self.pair_with(&self.code().await, name).await;
        assert_eq!(reply.status, 200, "{}", reply.text());
        let value = reply.json();
        (str(&value["deviceId"]).into(), str(&value["token"]).into())
    }

    async fn token(&self) -> String {
        self.pair("Test phone").await.1
    }

    async fn hello(&self, token: &str) -> Value {
        let reply = self.get("/phone/v1/hello", token).await;
        assert_eq!(reply.status, 200);
        reply.json()
    }

    fn advance(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::Relaxed);
    }

    /// The requests that came to the loopback server since the last call.
    fn seen(&self) -> Vec<Record> {
        std::mem::take(&mut self.records.borrow_mut())
    }

    fn seen_urls(&self) -> Vec<String> {
        self.seen().into_iter().map(|record| record.url).collect()
    }

    async fn close_loopback(&self) {
        self.loopback.close_all_connections();
        self.loopback.close().await;
    }

    async fn socket(&self) -> Socket {
        let status = self.gateway.status().await.unwrap();
        assert!(status.running, "{}", status.error);
        Socket::open(self.port.get()).await
    }
}

/// `local` with one thread for the files, which `hold_files` can stop.
fn local_with_one_file_thread<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

/// Each file step waits until the result goes away.
fn hold_files() -> std::sync::mpsc::Sender<()> {
    let (free, held) = std::sync::mpsc::channel();
    tokio::task::spawn_blocking(move || held.recv());
    free
}

/// Time for the steps that need no file. Each short wait is a turn of the runtime, so a busy PC cannot take them all away.
async fn settle() {
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// The value of a pairing link.
fn link_value(link: &str, name: &str) -> String {
    let url = url::Url::parse(link).unwrap();
    url.query_pairs().find(|(key, _)| key == name).unwrap_or_else(|| panic!("{name} in {link}")).1.into_owned()
}

/// A client that writes its own bytes.
struct Socket(TlsStream<TcpStream>);

impl Socket {
    async fn open(port: u16) -> Self {
        // The system can hold many MB for a client that reads slowly. A small buffer makes the gateway wait only for a short time.
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(256 * 1024).unwrap();
        let stream = socket.connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await.unwrap();
        let connector = TlsConnector::from(tls::pinned_client(None).unwrap());
        Self(connector.connect(ServerName::try_from("asb").unwrap(), stream).await.unwrap())
    }

    async fn write(&mut self, text: impl AsRef<[u8]>) {
        self.0.write_all(text.as_ref()).await.unwrap();
        self.0.flush().await.unwrap();
    }

    /// All bytes until the server ends the connection.
    async fn rest(&mut self) -> String {
        let mut bytes = Vec::new();
        let _ = tokio::time::timeout(LIMIT, self.0.read_to_end(&mut bytes)).await.expect("the end of the connection");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The bytes of one reply, or `None` when the connection ended.
    async fn reply(&mut self) -> Option<String> {
        let mut bytes = Vec::new();
        while !is_whole(&String::from_utf8_lossy(&bytes)) {
            let count = tokio::time::timeout(LIMIT, self.0.read_buf(&mut bytes)).await.expect("a reply").ok()?;
            if count == 0 {
                return None;
            }
        }
        Some(String::from_utf8(bytes).unwrap())
    }
}

/// The body has all the bytes that `Content-Length` promises.
fn is_whole(reply: &str) -> bool {
    reply.to_ascii_lowercase().split_once("\r\n\r\n").is_some_and(|(head, body)| {
        let length = head.lines().find_map(|line| line.strip_prefix("content-length: "));
        length.and_then(|length| length.parse().ok()) == Some(body.len())
    })
}

/// Waits for a state of the gateway that another task changes.
async fn until(what: &str, mut is_there: impl AsyncFnMut() -> bool) {
    for _ in 0..1000 {
        if is_there().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{what}");
}
