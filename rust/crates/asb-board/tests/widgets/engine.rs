//! A made-up engine on a free port of this PC, for the board window.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use serde_json::Value;

pub struct Answer {
    status: u16,
    body: Vec<u8>,
    tag: Option<&'static str>,
}

#[derive(Default)]
struct State {
    requests: Vec<String>,
    answers: HashMap<String, Arc<Answer>>,
    /// What `/api/events` sends. `None`: the board waits for the headers.
    stream: Option<String>,
    streams: Vec<TcpStream>,
    is_held: bool,
    /// The actions of a session (the last part of a route) whose requests wait, and how many wait now
    held_actions: HashSet<&'static str>,
    waiting: HashMap<String, usize>,
}

impl State {
    fn answer(&self, route: &str, path: &str) -> Option<Arc<Answer>> {
        let older = path.contains("&before=").then(|| self.answers.get(&format!("{route}?before"))).flatten();
        older.or_else(|| self.answers.get(route)).cloned()
    }
}

/// A route gives its reply until it gets another one. The status 0 closes the connection with no reply, and `<route>?before` is the reply of a route
/// with this query. Each request is one line: method, path, headers, and body.
pub struct Engine {
    pub base: String,
    port: u16,
    state: Arc<Mutex<State>>,
}

impl Engine {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let state = shared.clone();
                std::thread::spawn(move || answer(connection, port, &state));
            }
        });
        Self { base: format!("http://127.0.0.1:{port}"), port, state }
    }

    pub fn say(&self, route: &str, reply: &Value) {
        self.say_with(route, 200, reply, None);
    }

    pub fn say_with(&self, route: &str, status: u16, reply: &Value, tag: Option<&'static str>) {
        let answer = Answer { status, body: reply.to_string().into_bytes(), tag };
        self.state.lock().unwrap().answers.insert(route.into(), Arc::new(answer));
    }

    pub fn set_stream(&self, stream: &str) {
        self.state.lock().unwrap().stream = Some(stream.into());
    }

    /// Sends more events to the open streams.
    pub fn send_event(&self, name: &str, data: &Value) {
        for stream in &mut self.state.lock().unwrap().streams {
            write!(stream, "event: {name}\ndata: {data}\n\n").unwrap();
        }
    }

    pub fn end_streams(&self) {
        for stream in self.state.lock().unwrap().streams.drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn open_streams(&self) -> usize {
        self.state.lock().unwrap().streams.len()
    }

    /// While the engine holds its replies, each request waits.
    pub fn hold(&self, is_held: bool) {
        self.state.lock().unwrap().is_held = is_held;
    }

    /// The requests of an action of a session wait, for example `chat`.
    pub fn hold_action(&self, action: &'static str, is_held: bool) {
        let mut state = self.state.lock().unwrap();
        if is_held {
            state.held_actions.insert(action);
        } else {
            state.held_actions.remove(action);
        }
    }

    /// How many requests of a held action wait
    pub fn waiting(&self, action: &str) -> usize {
        let state = self.state.lock().unwrap();
        if state.held_actions.contains(action) { state.waiting.get(action).copied().unwrap_or_default() } else { 0 }
    }

    pub fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().unwrap().requests)
    }

    /// The method and the path of each request
    pub fn routes(&self) -> Vec<String> {
        self.requests().iter().map(|line| line.split(" [").next().unwrap().to_owned()).collect()
    }

    pub fn count(&self, route: &str) -> usize {
        self.routes().iter().filter(|line| line.split(' ').nth(1).unwrap().split('?').next() == Some(route)).count()
    }

    /// The bodies of the requests to a route
    pub fn bodies(&self, route: &str) -> Vec<Value> {
        let lines = self.requests();
        let lines = lines.iter().filter(|line| line.contains(&format!(" {route} [")));
        lines.map(|line| serde_json::from_str(line.split_once("] ").unwrap().1).unwrap()).collect()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.hold(false);
        self.end_streams();
        // The listener ends with the process.
        let _ = self.port;
    }
}

fn answer(connection: TcpStream, port: u16, state: &Mutex<State>) -> Option<()> {
    let mut reader = BufReader::new(connection.try_clone().ok()?);
    let mut line = || {
        let mut text = String::new();
        reader.read_line(&mut text).ok()?;
        Some(text.trim_end().to_owned())
    };
    let start = line()?;
    let (method, path) = start.strip_suffix(" HTTP/1.1")?.split_once(' ')?;
    let mut headers = Vec::new();
    while let Some(header) = line().filter(|header| !header.is_empty()) {
        let (name, value) = header.split_once(':')?;
        headers.push((name.to_lowercase(), value.trim().to_owned()));
    }
    let header = |name: &str| headers.iter().find(|(known, _)| known == name).map(|(_, value)| value.clone());
    let mut body = vec![0; header("content-length").map_or(0, |length| length.parse().unwrap())];
    reader.read_exact(&mut body).ok()?;
    let mut shown: Vec<_> = headers.iter().map(|(name, value)| format!("{name}={value}")).collect();
    shown.sort();
    let request = format!("{method} {path} [{}] {}", shown.join(" "), String::from_utf8_lossy(&body));
    let route = path.split('?').next()?;
    let mut connection = connection;
    let mut known = {
        let mut state = state.lock().unwrap();
        // The board asks again when it got no headers for 30 seconds: that is only the time of a slow run.
        let is_late_stream = route == "/api/events" && state.stream.is_none() && !state.streams.is_empty();
        if !is_late_stream {
            state.requests.push(request.replace(&format!(":{port}"), ":<port>"));
        }
        if route == "/api/events" {
            if let Some(stream) = &state.stream {
                write!(connection, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\r\n{stream}")
                    .ok()?;
            }
            state.streams.push(connection);
            return None;
        }
        state.answer(route, path)
    };
    let action = route.rsplit('/').next()?;
    *state.lock().unwrap().waiting.entry(action.into()).or_default() += 1;
    let known = loop {
        let mut state = state.lock().unwrap();
        if !state.is_held && !state.held_actions.contains(action) {
            *state.waiting.get_mut(action)? -= 1;
            break known;
        }
        // The reply of a held action can change while it waits.
        if state.held_actions.contains(action) {
            known = state.answer(route, path);
        }
        drop(state);
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let empty = Arc::new(Answer { status: 200, body: b"{}".into(), tag: None });
    let Answer { status, body, tag } = &*known.unwrap_or(empty);
    let is_known = tag.is_some() && header("if-none-match").as_deref() == *tag;
    let (status, body) = if is_known { (304, &[][..]) } else { (*status, &body[..]) };
    if status == 0 {
        return connection.shutdown(Shutdown::Both).ok();
    }
    let tag = tag.map_or_else(String::new, |tag| format!("ETag: {tag}\r\n"));
    let length = body.len();
    write!(
        connection,
        "HTTP/1.1 {status} Reply\r\n{tag}Content-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
    )
    .ok()?;
    connection.write_all(body).ok()
}
