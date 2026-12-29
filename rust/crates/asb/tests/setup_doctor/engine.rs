//! A made-up engine: an HTTP server on a free port, with the runtime record in a temporary home.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use asb_core::platform::Env;
use asb_core::safe_file::{create_private_dir, write_atomic};
use serde_json::{Value, json};
use tempfile::TempDir;

/// `GET /api/group` and the like, with the status and the body of the reply. The status 0 is a request that gets no reply.
pub type Replies = HashMap<String, (u16, Value)>;

pub struct Engine {
    pub home: TempDir,
    pub env: Env,
    pub replies: Arc<Mutex<Replies>>,
    /// The method and the route, the token, and the body of each request.
    records: Arc<Mutex<Vec<[Value; 3]>>>,
}

pub fn token() -> String {
    "c".repeat(64)
}

impl Engine {
    pub fn new(replies: Replies) -> Self {
        let home = tempfile::tempdir().unwrap();
        let mut env = Env::default();
        for (name, folder) in [
            ("HOME", ""),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ] {
            env.insert(name.to_owned(), home.path().join(folder).to_str().unwrap().trim_end_matches('/').to_owned());
        }
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let folder = home.path().join("runtime/asb");
        create_private_dir(&folder).unwrap();
        let runtime = json!({ "schema": 1, "pid": std::process::id(), "port": port, "sourceToken": token() });
        write_atomic(folder.join("service.json"), runtime.to_string().as_bytes(), 0o600).unwrap();
        let engine = Self { home, env, replies: Arc::new(Mutex::new(replies)), records: Arc::default() };
        let (replies, records) = (engine.replies.clone(), engine.records.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                serve(stream.unwrap(), &replies, &records);
            }
        });
        engine
    }

    pub fn reply(&self, route: &str, status: u16, body: Value) {
        self.replies.lock().unwrap().insert(route.to_owned(), (status, body));
    }

    pub fn take_records(&self) -> Vec<[Value; 3]> {
        std::mem::take(&mut self.records.lock().unwrap())
    }
}

fn serve(mut stream: TcpStream, replies: &Mutex<Replies>, records: &Mutex<Vec<[Value; 3]>>) {
    let mut bytes = Vec::new();
    let mut chunk = [0; 64 * 1024];
    let (head, body) = loop {
        let size = stream.read(&mut chunk).unwrap();
        assert_ne!(size, 0);
        bytes.extend_from_slice(&chunk[..size]);
        let text = String::from_utf8_lossy(&bytes);
        let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
        let length = header(head, "content-length").map_or(0, |length| length.parse().unwrap());
        if body.len() >= length {
            break (head.to_owned(), body.to_owned());
        }
    };
    let route = head.lines().next().unwrap().trim_end_matches(" HTTP/1.1");
    let body = if body.is_empty() { Value::Null } else { serde_json::from_str(&body).unwrap() };
    records.lock().unwrap().push([json!(route), json!(header(&head, "x-asb-source-token")), body]);
    let reply = replies.lock().unwrap().get(route).cloned();
    let (status, body) = reply.unwrap_or_else(|| (404, json!({ "error": "Route is not available in ASB." })));
    if status == 0 {
        // The connection stays open.
        return std::mem::forget(stream);
    }
    let body = body.to_string();
    let head = format!("HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}", body.len());
    let _ = write!(stream, "{head}\r\nconnection: close\r\n\r\n{body}");
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    let line = head.lines().find(|line| line.to_ascii_lowercase().starts_with(&format!("{name}:")))?;
    Some(line[name.len() + 1..].trim())
}
