use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use asb_board::net::events::{BoardEvent, EventStream, EventTimes};

use super::wait_until;

const CONNECTED: &str =
    "event: connected\ndata: {\"version\":0,\"reason\":\"connected\",\"sources\":{},\"uiClient\":true}\n\n";
const DIRTY: &str = "event: dashboard\ndata: {\"reason\":\"source-dirty\"}\n\n";
const HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\r\n";

/// A made-up engine: `reply` gets each connection after its request, in an own thread.
struct Engine {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Engine {
    fn start(reply: impl Fn(TcpStream) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (known, reply) = (requests.clone(), Arc::new(reply));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let head = BufReader::new(&stream).lines().map_while(Result::ok).take_while(|line| !line.is_empty());
                let head: Vec<String> = head.collect();
                known.lock().unwrap().push(head.join("\n"));
                let reply = reply.clone();
                thread::spawn(move || reply(stream));
            }
        });
        Self { base, requests }
    }

    /// An engine that sends this and then keeps the connection open.
    fn sending(data: impl Into<Vec<u8>>) -> Self {
        let data = data.into();
        Self::start(move |mut stream| {
            let _ = stream.write_all(&data);
            thread::sleep(Duration::from_secs(20));
        })
    }

    fn paths(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests.iter().map(|head| head.split(' ').nth(1).unwrap().to_owned()).collect()
    }
}

fn listen(engine: &Engine, ui_client: Option<&str>, times: EventTimes) -> (EventStream, Receiver<BoardEvent>) {
    let (send, events) = channel();
    let stream = EventStream::start_with(&engine.base, ui_client, times, move |event| {
        let _ = send.send(event);
    });
    (stream.unwrap(), events)
}

fn next(events: &Receiver<BoardEvent>) -> BoardEvent {
    events.recv_timeout(Duration::from_secs(5)).unwrap()
}

/// The events up to the `Dashboard` of `DIRTY` or a `Lost`
fn all_events(events: &Receiver<BoardEvent>) -> Vec<BoardEvent> {
    let mut all = Vec::new();
    while !matches!(all.last(), Some(BoardEvent::Dashboard | BoardEvent::Lost)) {
        all.push(next(events));
    }
    all
}

#[test]
fn the_event_stream_names_its_ui_client_and_reads_whether_the_engine_holds_it() {
    let (end, ended) = channel::<()>();
    let ended = Mutex::new(ended);
    let connected = CONNECTED.replace("\"uiClient\":true", "\"uiClient\":true,\"listEvents\":true");
    let engine = Engine::start(move |mut stream| {
        stream.write_all(format!("{HEAD}\n{connected}").as_bytes()).unwrap();
        let _ = ended.lock().unwrap().recv();
    });
    let client = "123e4567-e89b-12d3-a456-426614174000";
    let (stream, events) = listen(&engine, Some(client), EventTimes::default());
    let connect = [BoardEvent::Connected, BoardEvent::Inbox, BoardEvent::Found];
    assert_eq!([next(&events), next(&events), next(&events)], connect);
    assert_eq!(engine.paths(), [format!("/api/events?ui={client}")]);
    let flags = |stream: &EventStream| {
        (stream.is_connected(), stream.holds_ui(), stream.has_list_events(), stream.connections())
    };
    assert_eq!(flags(&stream), (true, true, true, 1));
    let head = engine.requests.lock().unwrap()[0].to_lowercase();
    assert!(head.contains("\naccept: text/event-stream") && head.contains("\naccept-encoding: identity"), "{head}");
    assert!(head.contains(&format!("\nhost: {}", engine.base.trim_start_matches("http://"))), "{head}");
    assert!(!head.contains("token") && !head.contains("origin"), "{head}");
    end.send(()).unwrap();
    assert_eq!(next(&events), BoardEvent::Lost);
    assert_eq!(flags(&stream), (false, false, false, 1));
    for (index, ui_client) in [(1, None), (2, Some(""))] {
        let (_plain, events) = listen(&engine, ui_client, EventTimes::default());
        next(&events);
        assert_eq!(engine.paths()[index], "/api/events");
    }
}

/// The window half of `test_tick_reads_the_list_unless_the_connected_stream_sends_every_list_change` comes with the board window.
#[test]
fn the_connected_event_says_whether_every_list_change_comes() {
    for (data, holds_ui, has_list_events) in [
        (r#"{"version":0,"reason":"connected","sources":{},"listEvents":true}"#, false, true),
        (r#"{"uiClient":true}"#, true, false),
        (r#"{"uiClient":1,"listEvents":"true"}"#, false, false),
        ("not json", false, false),
        ("[]", false, false),
    ] {
        let engine = Engine::sending(format!("{HEAD}event: connected\ndata: {data}\n\n"));
        let (stream, events) = listen(&engine, None, EventTimes::default());
        assert_eq!(next(&events), BoardEvent::Connected);
        let flags = (stream.is_connected(), stream.holds_ui(), stream.has_list_events(), stream.connections());
        assert_eq!(flags, (true, holds_ui, has_list_events, 1), "{data}");
    }
}

#[test]
fn event_stream_survives_silence_and_closes_live_blocked_read() {
    let engine = Engine::start(|mut stream| {
        stream.write_all(HEAD.as_bytes()).unwrap();
        thread::sleep(Duration::from_millis(400));
        let _ = stream.write_all(DIRTY.as_bytes());
        thread::sleep(Duration::from_secs(20));
    });
    let times = EventTimes { reply: Duration::from_millis(100), ..EventTimes::default() };
    let (stream, events) = listen(&engine, None, times);
    assert!(events.recv_timeout(Duration::from_millis(300)).is_err());
    assert_eq!(next(&events), BoardEvent::Dashboard);
    assert_eq!(engine.paths(), ["/api/events"]);
    let started = Instant::now();
    stream.stop();
    wait_until(|| stream.is_finished());
    assert!(started.elapsed() < Duration::from_millis(500));
    // A closed stream sends no `Lost`.
    assert!(events.try_recv().is_err());
}

#[test]
fn event_stream_passes_only_valid_show_window_events() {
    let data = [
        r#"{"window":"usage","clientId":"board-b"}"#,
        r#"{"window":"preferences","clientId":"board-a"}"#,
        r#"["usage", "board-a"]"#,
        r#"{"window":"usage"}"#,
        r#"{"window":"usage","clientId":7}"#,
        "not json",
        r#"{"window":"messages","clientId":"board-a"}"#,
        r#"{"window":"board","clientId":"board-a"}"#,
        r#"{"window":"search","clientId":"board-a"}"#,
    ];
    let events = data.map(|data| format!("event: show-window\ndata: {data}\n\n")).concat();
    let engine = Engine::sending(format!("{HEAD}{events}{DIRTY}"));
    let (_stream, events) = listen(&engine, None, EventTimes::default());
    let show = |window: &str, client: &str| BoardEvent::ShowWindow { window: window.into(), client_id: client.into() };
    let expected = [
        show("usage", "board-b"),
        show("messages", "board-a"),
        show("board", "board-a"),
        show("search", "board-a"),
        BoardEvent::Dashboard,
    ];
    assert_eq!(all_events(&events), expected);
    // The bad data did not drop the connection.
    assert_eq!(engine.paths(), ["/api/events"]);
}

#[test]
fn event_stream_passes_only_valid_sound_events() {
    let data = [
        r#"{"file":"opencode_staplebops_01.wav","clientId":"board-a"}"#,
        r#"{"file":"other.wav","clientId":"board-a"}"#,
        r#"{"file":"../opencode_nope_03.wav","clientId":"board-a"}"#,
        r#"{"file":"opencode_nope_03.wav","clientId":7}"#,
        r#"{"file":"opencode_nope_03.wav"}"#,
        "not json",
        r#"["opencode_nope_03.wav", "board-a"]"#,
        r#"{"file":"opencode_staplebops_02.wav","clientId":"board-b"}"#,
        r#"{"file":"opencode_staplebops_04.wav","clientId":"board-a"}"#,
        r#"{"file":"opencode_nope_03.wav","clientId":"board-a"}"#,
    ];
    let events = data.map(|data| format!("event: sound\ndata: {data}\n\n")).concat();
    let engine = Engine::sending(format!("{HEAD}{events}{DIRTY}"));
    let (_stream, events) = listen(&engine, None, EventTimes::default());
    let sound = |file: &str, client: &str| BoardEvent::Sound { file: file.into(), client_id: client.into() };
    let expected = [
        sound("opencode_staplebops_01.wav", "board-a"),
        sound("opencode_staplebops_02.wav", "board-b"),
        sound("opencode_staplebops_04.wav", "board-a"),
        sound("opencode_nope_03.wav", "board-a"),
        BoardEvent::Dashboard,
    ];
    assert_eq!(all_events(&events), expected);
    assert_eq!(engine.paths(), ["/api/events"]);
}

/// The rules of the lines: each case has the data before `DIRTY`, and whether it ends the connection.
#[test]
fn the_stream_keeps_the_limits_of_its_lines_and_events() {
    let with_line_of = |size: usize| format!("data: {}\n\n", "x".repeat(size - 7));
    let cases: [(Vec<u8>, bool); 16] = [
        (b": ping\nid: 1\nretry: 5\nodd\n\n".into(), false),
        (b"event: other\ndata: {}\n\n".into(), false),
        // An event with no data does nothing, and its name does not stay for the next one.
        (b"event: dashboard\n\ndata: not json\n\n".into(), false),
        (b"event: dashboard\r\ndata: []\r\n\r\n".into(), false),
        (b"event: dashboard\ndata: {\"reason\":\ndata: \"connected\"}\n\n".into(), false),
        (b"event: show-window\n\nevent: sound\n\n".into(), false),
        (with_line_of(4096).into(), false),
        (with_line_of(4097).into(), true),
        (vec![b'x'; 4097], true),
        (format!("data: {0}\ndata: {0}\n\n", "x".repeat(2048)).into(), false),
        (format!("data: {0}\ndata: {0}x\n\n", "x".repeat(2048)).into(), true),
        // The limit counts characters.
        (format!("data: {0}\ndata: {0}\n\n", "é".repeat(2000)).into(), false),
        (b"data: \xff\n\n".into(), true),
        (b": \xff\n".into(), true),
        (b"event: dashboard\ndata: not json\n\n".into(), true),
        (b"event: dashboard\ndata: 5\n\n".into(), false),
    ];
    for (data, ends) in cases {
        let shown = String::from_utf8_lossy(&data[..data.len().min(60)]).into_owned();
        let engine = Engine::sending([HEAD.as_bytes(), &data, DIRTY.as_bytes()].concat());
        let (_stream, events) = listen(&engine, None, EventTimes::default());
        let expected = if ends { BoardEvent::Lost } else { BoardEvent::Dashboard };
        assert_eq!(all_events(&events), [expected], "{shown:?}");
    }
}

/// `local_base_url` accepts each of these forms and gives it on as it is. The engine compares the whole `Host` header.
#[test]
fn the_stream_connects_to_each_form_of_the_address_that_the_board_accepts() {
    for form in [
        "http://127.0.0.1:<port>/",
        "HTTP://127.0.0.1:<port>",
        "Http://127.0.0.1:<port>",
        " http://127.0.0.1:<port>",
        "\u{1}ht\ttp:\r//127.0.0.1:\n<port>/\n",
        "http://@127.0.0.1:<port>",
        "http://:@127.0.0.1:<port>",
        "http://127.0.0.1:<port>?",
        "http://127.0.0.1:<port>#",
        "http://127.0.0.1:<port>/?#",
        "http://127.0.0.1:0<port>",
    ] {
        let mut engine = Engine::sending(format!("{HEAD}{CONNECTED}"));
        let host = engine.base.trim_start_matches("http://").to_owned();
        engine.base = form.replace("<port>", host.rsplit(':').next().unwrap());
        let (stream, events) = listen(&engine, None, EventTimes::default());
        assert_eq!(
            [next(&events), next(&events), next(&events)],
            [BoardEvent::Connected, BoardEvent::Inbox, BoardEvent::Found],
            "{form:?}"
        );
        assert_eq!(stream.connections(), 1);
        let head = engine.requests.lock().unwrap()[0].to_lowercase();
        assert!(head.contains(&format!("\nhost: {host}\n")), "{form:?}: {head}");
    }
}

#[test]
fn a_dashboard_event_reads_the_list_for_each_reason_but_two() {
    for (data, expected) in [
        ("{}", BoardEvent::Dashboard),
        (r#"{"reason":5}"#, BoardEvent::Dashboard),
        (r#"{"reason":"connector-inbox"}"#, BoardEvent::Inbox),
        // Each white space of Python before the data goes.
        ("\t\u{1c}\u{a0}\u{3000} {\"reason\":\"connector-inbox\"}", BoardEvent::Inbox),
        // The first event does nothing: only the one after it counts.
        ("{\"reason\":\"connected\"}\n\nevent:dashboard\ndata:{\"reason\":\"connector-inbox\"}", BoardEvent::Inbox),
        ("[]\n\nevent:dashboard\ndata:{\"reason\":\"connector-inbox\"}", BoardEvent::Inbox),
        ("NaN\n\nevent:dashboard\ndata:{\"reason\":\"connector-inbox\"}", BoardEvent::Inbox),
        ("123456789012345678901234\n\nevent:dashboard\ndata:{\"reason\":\"connector-inbox\"}", BoardEvent::Inbox),
    ] {
        let engine = Engine::sending(format!("{HEAD}event:dashboard\ndata:{data}\n\n"));
        let (_stream, events) = listen(&engine, None, EventTimes::default());
        assert_eq!(next(&events), expected, "{data}");
    }
}

/// Each result is from a run of the baseline.
#[test]
fn the_stream_reads_the_reply_of_another_program_as_python_does() {
    let head = |lines: &str| format!("HTTP/1.1 200 OK\r\n{lines}\r\n\r\n{DIRTY}");
    let cases = [
        // The last line has no line end. An empty one also ends its event.
        (format!("{HEAD}event: dashboard\ndata: {{}}\n\r"), true),
        (format!("{HEAD}event: dashboard\ndata: {{}}\n"), false),
        (format!("{HEAD}event: dashboard\ndata: {{}}"), false),
        (format!("HTTP/1.1 100 Continue\r\n\r\n{HEAD}{DIRTY}"), true),
        (format!("HTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\n{HEAD}{DIRTY}"), false),
        ("HTTP/1.1 103 Early Hints\r\n\r\n".into(), false),
        (head("Content-Type: text/event-stream\r\nContent-Type: a/b"), false),
        (head("Content-Type: text/event-stream; charset=utf-8\r\nContent-Type: a/b"), true),
        (head("Content-Type: text/event-stream\r\nX: a\r\n b"), true),
    ];
    for (data, has_event) in cases {
        let sent = data.clone();
        let engine = Engine::start(move |mut stream| stream.write_all(sent.as_bytes()).unwrap());
        let (_stream, events) = listen(&engine, None, EventTimes::default());
        let expected: &[BoardEvent] =
            if has_event { &[BoardEvent::Dashboard, BoardEvent::Lost] } else { &[BoardEvent::Lost] };
        for event in expected {
            assert_eq!(next(&events), *event, "{data:?}");
        }
    }
}

#[test]
fn a_reply_that_is_no_event_stream_ends_the_try_and_the_next_one_comes_after_the_wait() {
    let heads = [
        "HTTP/1.1 404 Not Found\r\nContent-Type: text/event-stream\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream-odd\r\n\r\n",
        "HTTP/1.1 200 OK\r\n\r\n",
        "odd\r\n\r\n",
    ];
    for head in heads {
        let engine = Engine::sending(format!("{head}{CONNECTED}"));
        let times = EventTimes { retry: Duration::from_millis(80), ..EventTimes::default() };
        let (stream, events) = listen(&engine, None, times);
        let started = Instant::now();
        assert_eq!([next(&events), next(&events)], [BoardEvent::Lost, BoardEvent::Lost], "{head}");
        assert!(started.elapsed() >= Duration::from_millis(80));
        assert_eq!(stream.connections(), 0);
    }
}

#[test]
fn no_engine_and_no_reply_give_lost_and_a_stop_ends_the_wait() {
    let closed = Engine { base: "http://127.0.0.1:1".into(), requests: Arc::default() };
    let silent = Engine::start(|stream| {
        thread::sleep(Duration::from_secs(20));
        drop(stream);
    });
    for engine in [closed, silent] {
        let times = EventTimes { reply: Duration::from_millis(100), ..EventTimes::default() };
        let (stream, events) = listen(&engine, None, times);
        assert_eq!(next(&events), BoardEvent::Lost);
        let started = Instant::now();
        stream.stop();
        wait_until(|| stream.is_finished());
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(events.try_recv().is_err());
    }
}
