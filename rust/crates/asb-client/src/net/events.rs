//! The event stream of the engine (server-sent events), in its own thread.

use std::fmt::Write;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full};
use hyper::{Request, StatusCode, header};
use serde_json::Value;
use tokio::sync::Notify;

use super::request::Connection;
use super::start_thread;
use crate::logic::cards::start::BOARD_SOUND_FILES;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};

const WINDOWS: [&str; 4] = ["board", "messages", "usage", "search"];
/// The most bytes of a line with its end, and the most characters of the data of one event
const EVENT_LIMIT: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardEvent {
    /// The engine accepted the stream: the window reads its data again.
    Connected,
    /// The session list changed.
    Dashboard,
    /// The tray asks the board that reported last to open a window.
    ShowWindow {
        window: String,
        client_id: String,
    },
    Sound {
        file: String,
        client_id: String,
    },
    /// The queue of an AI account can have changed. It also comes at each connect.
    Inbox,
    /// The stream cannot connect, or it ended.
    Lost,
    /// Comes at each connect, after `Connected` and `Inbox`.
    Found,
}

/// The time limits of the stream. Only tests change them.
#[derive(Clone, Copy, Debug)]
pub struct EventTimes {
    /// For the connection and for the headers of the reply. A silent stream after them stays open.
    pub reply: Duration,
    /// From the end of a stream to the next try
    pub retry: Duration,
}

impl Default for EventTimes {
    fn default() -> Self {
        Self { reply: Duration::from_secs(30), retry: Duration::from_secs(5) }
    }
}

#[derive(Default)]
struct Status {
    is_connected: AtomicBool,
    holds_ui: AtomicBool,
    has_list_events: AtomicBool,
    connections: AtomicU64,
    is_stopped: AtomicBool,
    stop: Notify,
}

/// The stream connects again after each end, until it is dropped.
pub struct EventStream {
    status: Arc<Status>,
    worker: JoinHandle<()>,
}

impl EventStream {
    /// The engine keeps the UI client as open while the stream lives; the Messages and Usage windows have none. `send` is called in the thread of the
    /// stream. An error when the system gives no thread.
    pub fn start(base: &str, ui_client: Option<&str>, send: impl Fn(BoardEvent) + Send + 'static) -> io::Result<Self> {
        Self::start_with(base, ui_client, EventTimes::default(), send)
    }

    pub fn start_with(
        base: &str,
        ui_client: Option<&str>,
        times: EventTimes,
        send: impl Fn(BoardEvent) + Send + 'static,
    ) -> io::Result<Self> {
        let status = Arc::new(Status::default());
        let ui_client = ui_client.filter(|client| !client.is_empty());
        let route = ui_client.map_or("/api/events".into(), |client| format!("/api/events?ui={}", quote(client)));
        let reader = Reader { host: server(base), route, times, send, status: status.clone() };
        Ok(Self { status, worker: start_thread(move || reader.run())? })
    }

    /// From the `connected` event of the engine to the end of the stream: each list change then comes as an event.
    pub fn is_connected(&self) -> bool {
        self.status.is_connected.load(Ordering::Acquire)
    }

    /// The engine of this connection said that the stream holds the UI client.
    pub fn holds_ui(&self) -> bool {
        self.status.holds_ui.load(Ordering::Acquire)
    }

    /// Only an engine with timer scans sends an event for every list change (also status expiry).
    pub fn has_list_events(&self) -> bool {
        self.status.has_list_events.load(Ordering::Acquire)
    }

    /// The number of `connected` events
    pub fn connections(&self) -> u64 {
        self.status.connections.load(Ordering::Acquire)
    }

    /// Ends the stream at once, also while it waits. No event comes after an event that is being sent now.
    pub fn stop(&self) {
        self.status.is_stopped.store(true, Ordering::Release);
        self.status.stop.notify_one();
        self.worker.thread().unpark();
    }

    pub fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `<host>:<port>` of `urlsplit(base)`, for an address that `local_base_url` accepts: also `HTTP://`, an empty user, and an empty `?` or `#`. The
/// port has no zeros at its start.
fn server(base: &str) -> String {
    let url = base.replace(['\t', '\r', '\n'], "");
    let server = url.split_once("://").map_or("", |(_, rest)| rest);
    let server = server.split(['/', '?', '#']).next().unwrap_or_default();
    let server = server.rsplit_once('@').map_or(server, |(_, host)| host);
    let (host, port) = server.split_once(':').unwrap_or((server, ""));
    format!("{host}:{}", port.trim_start_matches('0'))
}

/// `http.client` leaves out port 80. The engine then refuses the stream, as in the baseline.
fn host_header(server: &str) -> &str {
    server.strip_suffix(":80").unwrap_or(server)
}

/// `urllib.parse.quote(text)`
fn quote(text: &str) -> String {
    text.bytes().fold(String::new(), |mut quoted, byte| {
        if byte.is_ascii_alphanumeric() || b"_.-~/".contains(&byte) {
            quoted.push(byte.into());
        } else {
            let _ = write!(quoted, "%{byte:02X}");
        }
        quoted
    })
}

struct Reader<F> {
    host: String,
    route: String,
    times: EventTimes,
    send: F,
    status: Arc<Status>,
}

/// An event before its empty line
#[derive(Default)]
struct Event {
    name: String,
    data: Vec<String>,
}

impl<F: Fn(BoardEvent) + Send + 'static> Reader<F> {
    fn is_stopped(&self) -> bool {
        self.status.is_stopped.load(Ordering::Acquire)
    }

    fn emit(&self, event: BoardEvent) {
        if !self.is_stopped() {
            (self.send)(event);
        }
    }

    fn run(&self) {
        while !self.is_stopped() {
            if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                runtime.block_on(async {
                    tokio::select! {
                        () = self.status.stop.notified() => {}
                        _ = self.read() => {}
                    }
                });
            }
            for flag in [&self.status.is_connected, &self.status.holds_ui, &self.status.has_list_events] {
                flag.store(false, Ordering::Release);
            }
            self.emit(BoardEvent::Lost);
            let end = Instant::now() + self.times.retry;
            // A parked thread can wake with no reason.
            while !self.is_stopped()
                && let Some(rest) = end.checked_duration_since(Instant::now()).filter(|rest| !rest.is_zero())
            {
                thread::park_timeout(rest);
            }
        }
    }

    /// Reads one connection to its end. Each error only ends the connection, so it has no text.
    async fn read(&self) -> Option<()> {
        let request = Request::get(&self.route)
            .header(header::HOST, host_header(&self.host))
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::ACCEPT, "text/event-stream");
        let mut connection = Connection::open(&self.host, self.times.reply).await.ok()?;
        let mut request = request.body(Full::default()).ok()?;
        // Python skips only a 100 and takes each other early head as the reply.
        let early_reply = Arc::new(Notify::new());
        let callback = early_reply.clone();
        hyper::ext::on_informational(&mut request, move |head| {
            if head.status() != StatusCode::CONTINUE {
                callback.notify_one();
            }
        });
        let mut reply = tokio::select! {
            biased;
            () = early_reply.notified() => return None,
            reply = connection.send(request) => reply.ok()?,
        };
        connection.clear_time_limit();
        let kinds = reply.headers().get_all(header::CONTENT_TYPE).iter();
        let kinds: Vec<_> = kinds.map(|kind| String::from_utf8_lossy(kind.as_bytes())).collect();
        let is_stream = kinds.join(", ").split(';').next() == Some("text/event-stream");
        if reply.status() != StatusCode::OK || !is_stream {
            return None;
        }
        let (mut buffer, mut event) = (Vec::new(), Event::default());
        while let Some(frame) = reply.frame().await {
            buffer.extend_from_slice(frame.ok()?.data_ref()?);
            while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
                if end >= EVENT_LIMIT || self.is_stopped() {
                    return None;
                }
                let line: Vec<u8> = buffer.drain(..=end).collect();
                self.take_line(&mut event, std::str::from_utf8(&line).ok()?)?;
            }
            if buffer.len() > EVENT_LIMIT {
                return None;
            }
        }
        // The end of the stream also ends a last line.
        if buffer.is_empty() {
            return Some(());
        }
        self.take_line(&mut event, std::str::from_utf8(&buffer).ok()?)
    }

    fn take_line(&self, event: &mut Event, line: &str) -> Option<()> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return self.take_event(&std::mem::take(event));
        }
        if let Some(name) = line.strip_prefix("event:") {
            event.name = py::strip(name).into();
        } else if let Some(data) = line.strip_prefix("data:") {
            event.data.push(data.trim_start_matches(py::is_space).into());
            if event.data.iter().map(|data| py::char_len(data)).sum::<usize>() > EVENT_LIMIT {
                return None;
            }
        }
        Some(())
    }

    fn take_event(&self, event: &Event) -> Option<()> {
        let data = py::json_loads(&event.data.join("\n"));
        if event.name == "connected" {
            self.take_connected(data.unwrap_or_default().as_object());
            return Some(());
        }
        if event.data.is_empty() {
            return Some(());
        }
        match event.name.as_str() {
            "dashboard" => {
                let data = data.ok()?;
                // A number that `serde_json` cannot hold is an object too.
                match data.as_object().filter(|_| py::float_of(&data).is_none()).map(|data| data.text("reason")) {
                    Some("connector-inbox") => self.emit(BoardEvent::Inbox),
                    None | Some("connected") => {}
                    Some(_) => self.emit(BoardEvent::Dashboard),
                }
            }
            "show-window" => {
                if let Some((window, client_id)) = chosen(&data.unwrap_or_default(), "window", &WINDOWS) {
                    self.emit(BoardEvent::ShowWindow { window, client_id });
                }
            }
            "sound" => {
                if let Some((file, client_id)) = chosen(&data.unwrap_or_default(), "file", &BOARD_SOUND_FILES) {
                    self.emit(BoardEvent::Sound { file, client_id });
                }
            }
            _ => {}
        }
        Some(())
    }

    fn take_connected(&self, data: Option<&Row>) {
        let is_true = |key: &str| data.and_then(|data| data.get(key)) == Some(&Value::Bool(true));
        self.status.holds_ui.store(is_true("uiClient"), Ordering::Release);
        self.status.has_list_events.store(is_true("listEvents"), Ordering::Release);
        self.status.connections.fetch_add(1, Ordering::AcqRel);
        self.status.is_connected.store(true, Ordering::Release);
        self.emit(BoardEvent::Connected);
        self.emit(BoardEvent::Inbox);
        self.emit(BoardEvent::Found);
    }
}

/// The value of the key when it is one of the known ones, and the client that the event is for
fn chosen(data: &Value, key: &str, known: &[&str]) -> Option<(String, String)> {
    let value = data.get(key)?.as_str().filter(|value| known.contains(value))?;
    Some((value.into(), data.get("clientId")?.as_str()?.into()))
}

#[cfg(test)]
mod tests {
    use super::{host_header, server};

    /// The other tests cannot listen on port 80.
    #[test]
    fn only_port_80_is_not_in_the_host_header() {
        for (base, header) in [
            ("http://127.0.0.1:80", "127.0.0.1"),
            ("http://127.0.0.1:080/", "127.0.0.1"),
            ("http://127.0.0.1:8080", "127.0.0.1:8080"),
            ("http://127.0.0.1:4680", "127.0.0.1:4680"),
        ] {
            assert_eq!(host_header(&server(base)), header, "{base}");
        }
    }
}
