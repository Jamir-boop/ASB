//! Temporary homes, a made-up receiver, and a made-up engine.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use asb_bridge::peer::{
    Frame, Inbox, Peer, RegisterIdentity, Registration, codex_name_base, inbox, peers, register, socket_path,
};
use asb_core::js::{self, Lossless};
use asb_core::platform::Env;
use asb_core::process::{random_hex, random_uuid};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinSet, LocalSet, spawn_local};

#[cfg(unix)]
pub async fn accept_ws_unix<T: std::io::Read + std::io::Write>(
    mut stream: tokio::net::UnixStream,
    wrap: impl FnOnce(tokio::net::UnixStream) -> T,
    cfg: tungstenite::protocol::WebSocketConfig,
) -> Option<tungstenite::WebSocket<T>> {
    use base64::Engine as _;
    use sha1::{Digest as _, Sha1};
    let mut data = Vec::with_capacity(512);
    let mut chunk = [0u8; 4096];
    let sep = loop {
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&data[..sep]);
    let key = head.split("\r\n").find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case("sec-websocket-key").then(|| v.trim().to_owned())
    })?;
    let mut sha = Sha1::new();
    sha.update(key.as_bytes());
    sha.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = base64::engine::general_purpose::STANDARD.encode(sha.finalize());
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).await.ok()?;
    let rest = data.split_off(sep + 4);
    Some(tungstenite::WebSocket::from_partially_read(
        wrap(stream),
        rest,
        tungstenite::protocol::Role::Server,
        Some(cfg),
    ))
}

/// Runs async code as a Bridge process does, with a limit for a test that hangs.
pub fn run<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let limit = Duration::from_secs(300);
    LocalSet::new().block_on(&runtime, async { tokio::time::timeout(limit, work).await.expect("no end") })
}

/// Waits for a value that another task makes.
pub async fn until<T>(mut read: impl FnMut() -> Option<T>) -> T {
    for _ in 0..3000 {
        if let Some(value) = read() {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("no value in time");
}

pub async fn pause(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

pub fn text(path: impl AsRef<std::path::Path>) -> String {
    path.as_ref().to_str().unwrap().to_owned()
}

/// A folder with a short path in `/tmp`, because a socket path has a limit.
pub fn temporary(prefix: &str) -> TempDir {
    let root = if cfg!(windows) { std::env::temp_dir() } else { "/tmp".into() };
    let folder = tempfile::Builder::new().prefix(prefix).tempdir_in(root).unwrap();
    // As `mkdtemp`; tempfile follows the umask.
    asb_core::safe_file::set_mode(folder.path(), 0o700).unwrap();
    folder
}

/// `mkdirSync(path, { recursive: true, mode: 0o700 })`
pub fn make_dir(path: &str) {
    asb_core::runtime_text::bun::create_private_dir(path).unwrap();
}

pub fn write(path: &str, value: &Value) {
    fs::write(path, js::stringify(value)).unwrap();
    asb_core::safe_file::set_mode(path, 0o600).unwrap();
}

pub fn read_json(path: &str) -> Value {
    js::parse(&fs::read_to_string(path).unwrap()).unwrap()
}

pub fn env(values: &[(&str, &str)]) -> Env {
    values.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

/// The names of Codex rows, with a home folder that is not the one of this process.
pub fn identity(pid: u32, codex_home: &str) -> RegisterIdentity {
    let env = env(&[("CODEX_HOME", codex_home)]);
    let name_base = move |cwd: &str, id: &str| codex_name_base(&env, cwd, id);
    RegisterIdentity { name_base: Some(Rc::new(name_base)), ..RegisterIdentity::new(pid) }
}

/// The frames that an inbox got.
pub type Frames = Rc<RefCell<Vec<Frame>>>;

pub fn collect(frames: &Frames) -> impl Fn(Frame) -> io::Result<()> + 'static {
    let frames = Rc::clone(frames);
    move |frame| {
        frames.borrow_mut().push(frame);
        Ok(())
    }
}

pub fn contents(frames: &Frames) -> Vec<String> {
    frames.borrow().iter().map(|frame| frame.content().unwrap().to_string_lossy()).collect()
}

/// A registered receiver with a token, as the Bridge makes it on Windows.
pub struct Receiver {
    pub _root: TempDir,
    pub config_dir: String,
    pub token: String,
    pub frames: Frames,
    pub inbox: Inbox,
    pub registration: Registration,
    pub path: String,
}

pub async fn receiver() -> Receiver {
    let root = temporary("asb-platform-trip-");
    let folder = text(root.path());
    let (config_dir, directory) = (format!("{folder}/claude"), format!("{folder}/s"));
    make_dir(&directory);
    let token = random_hex(16);
    let frames = Frames::default();
    let inbox = inbox(&directory, collect(&frames), None, Some(&token)).unwrap();
    let identity = identity(std::process::id(), &format!("{folder}/codex"));
    let registration =
        register(&config_dir, &random_uuid(), &inbox.address, &folder, "idle", Some(token.clone()), identity).await;
    let path = socket_path(&inbox.address).unwrap();
    Receiver { _root: root, config_dir, token, frames, inbox, registration: registration.unwrap(), path }
}

impl Receiver {
    pub fn peer(&self) -> Peer {
        peers(&self.config_dir).unwrap().remove(0)
    }
}

/// A user frame with no session.
pub fn frame(content: &str) -> Lossless {
    json!({ "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": "uds:/dev/null",
        "message": { "role": "user", "content": content } })
    .into()
}

/// The answer of the made-up engine.
#[derive(Clone)]
pub enum Reply {
    Json(Value),
    Status(u16),
    /// The bytes of the whole reply; then the connection ends.
    Raw(Vec<u8>),
    /// No reply, but the connection stays open.
    Never,
    /// A reply after this time in ms.
    Late(u64, Value),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub method: String,
    pub route: String,
    /// The header lines in their order.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Call {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> Value {
        js::parse(&self.body).unwrap()
    }
}

/// A made-up ASB engine with its `service.json` in `<runtime folder>/asb`. Its end is the end of this value.
pub struct FakeEngine {
    pub calls: Rc<RefCell<Vec<Call>>>,
    pub port: u16,
    _server: JoinSet<()>,
}

impl FakeEngine {
    pub fn routes(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|call| call.route.clone()).collect()
    }
}

pub const ENGINE_TOKEN: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

pub async fn fake_engine(runtime_dir: &str, handler: impl Fn(&Call) -> Reply + 'static) -> FakeEngine {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let folder = format!("{runtime_dir}/asb");
    make_dir(&folder);
    let runtime = json!({ "pid": std::process::id(), "port": port, "schema": 1, "sourceToken": ENGINE_TOKEN });
    write(&format!("{folder}/service.json"), &runtime);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let (seen, handler) = (Rc::clone(&calls), Rc::new(handler));
    let mut server = JoinSet::new();
    server.spawn_local(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (seen, handler) = (Rc::clone(&seen), Rc::clone(&handler));
            spawn_local(async move {
                let Some((mut stream, call)) = read_call(stream).await else { return };
                seen.borrow_mut().push(call.clone());
                let bytes = match handler(&call) {
                    Reply::Json(value) => json_reply(&value),
                    Reply::Status(status) => {
                        format!("HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{{}}")
                            .into_bytes()
                    }
                    Reply::Raw(bytes) => bytes,
                    Reply::Never => {
                        // It ends when the client ends the connection.
                        let _ = stream.read(&mut [0; 1]).await;
                        return;
                    }
                    Reply::Late(ms, value) => {
                        pause(ms).await;
                        json_reply(&value)
                    }
                };
                let _ = stream.write_all(&bytes).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    FakeEngine { calls, port, _server: server }
}

fn json_reply(value: &Value) -> Vec<u8> {
    let body = js::stringify(value);
    format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

async fn read_call(mut stream: TcpStream) -> Option<(TcpStream, Call)> {
    let mut bytes = Vec::new();
    let end = loop {
        if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            break end;
        }
        if stream.read_buf(&mut bytes).await.ok()? == 0 {
            return None;
        }
    };
    let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, route) = (first.next()?.to_owned(), first.next()?.to_owned());
    let header = |line: &str| line.split_once(": ").map(|(name, value)| (name.to_lowercase(), value.to_owned()));
    let headers: Vec<(String, String)> = lines.map(|line| header(line).unwrap()).collect();
    let length =
        headers.iter().find(|(name, _)| name == "content-length").map_or(0, |(_, value)| value.parse().unwrap());
    while bytes.len() < end + 4 + length {
        stream.read_buf(&mut bytes).await.ok().filter(|count| *count > 0)?;
    }
    let body = String::from_utf8(bytes[end + 4..].to_vec()).unwrap();
    Some((stream, Call { method, route, headers, body }))
}
