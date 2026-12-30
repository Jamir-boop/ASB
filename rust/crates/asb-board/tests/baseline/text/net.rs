//! The requests to a fake engine on 127.0.0.1, and the `asb` commands with a fake program.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use asb_board::logic::chat_cards::CardStatus;
use asb_board::logic::chat_rules::{ANSWER_NOT_TAKEN, AnswerOutcome, CHAT_NONE, MESSAGE_FAILED, answer_outcome};
use asb_board::logic::machine_text::MACHINE_GROUP_LOST;
use asb_board::logic::py;
use asb_board::net::cli;
use asb_board::net::request::{self, Connection, Failure, Method, Reply, Request, request_json};
use asb_core::platform::Platform;
use serde_json::{Value, json};

use super::{VALUES, bytes, check_rows};

const TOKEN: &str = "abababababababababababababababab";

struct Received {
    line: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

/// An engine that takes one connection for each reply, sends its bytes, and closes the connection. `None` closes it with no reply.
struct Engine {
    base: String,
    thread: JoinHandle<Vec<Received>>,
}

impl Engine {
    fn start(replies: Vec<Option<Vec<u8>>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let thread = thread::spawn(move || {
            let serve = |reply: Option<Vec<u8>>| {
                let mut stream = listener.accept().unwrap().0;
                let received = read_request(&mut stream);
                if let Some(reply) = reply {
                    // The board can close first, for example after a bad first line.
                    let _ = stream.write_all(&reply);
                }
                let _ = stream.shutdown(Shutdown::Write);
                received
            };
            replies.into_iter().map(serve).collect()
        });
        Self { base, thread }
    }

    fn received(self) -> Vec<Received> {
        self.thread.join().unwrap()
    }
}

fn read_request(stream: &mut TcpStream) -> Received {
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut data = Vec::new();
    let mut read = |data: &mut Vec<u8>| {
        let mut part = [0; 65536];
        let length = stream.read(&mut part).unwrap();
        assert!(length > 0, "the request ends early");
        data.extend_from_slice(&part[..length]);
    };
    let head = loop {
        if let Some(end) = data.windows(4).position(|end| end == b"\r\n\r\n") {
            break end;
        }
        read(&mut data);
    };
    let text: String = data[..head].iter().map(|byte| char::from(*byte)).collect();
    let mut lines = text.split("\r\n").map(str::to_owned);
    let line = lines.next().unwrap();
    let headers: BTreeMap<String, String> = lines
        .map(|line| {
            let (name, value) = line.split_once(": ").unwrap();
            (name.to_lowercase(), value.to_owned())
        })
        .collect();
    let length: usize = headers.get("content-length").map_or(0, |length| length.parse().unwrap());
    while data.len() < head + 4 + length {
        read(&mut data);
    }
    Received { line, headers, body: data.split_off(head + 4) }
}

fn reply(status: u16, body: &str) -> Option<Vec<u8>> {
    Some(format!("HTTP/1.1 {status} Made-up\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into())
}

fn result_of(reply: Result<Reply, request::RequestError>) -> Result<Value, String> {
    match reply {
        Ok(Reply::Data(data)) => Ok(data.into()),
        Ok(Reply::NotModified) => Ok(Value::Null),
        Err(error) => Err(error.text),
    }
}

/// The result of one request with a token, and what the engine got.
fn exchange(route: &str, method: Method, status: u16, body: &str) -> (Result<Value, String>, Received) {
    let engine = Engine::start(vec![reply(status, body)]);
    let result = result_of(Request::new(&engine.base, route, method).send_with_token(TOKEN, None));
    (result, engine.received().remove(0))
}

fn error_of(route: &str, method: Method, status: u16, body: &str) -> String {
    exchange(route, method, status, body).0.unwrap_err()
}

/// The text for an engine that does not run.
fn closed_error(route: &str, method: Method) -> String {
    // No test server gets this port.
    result_of(Request::new("http://127.0.0.1:1", route, method).send_with_token(TOKEN, None)).unwrap_err()
}

/// Each kind of route with each kind of reply: the request that the engine gets, and the result or the error text.
#[test]
fn requests_and_their_results_are_those_of_the_baseline() {
    let (replies, headers) = (&VALUES["replies"], &VALUES["headers"]);
    let text = |value: &Value| value.as_str().map(str::to_owned);
    check_rows("requests", VALUES["requests"].as_array().unwrap(), |row| {
        let [route, method, body, tag, token, more_headers, reply, sent, result, error, new_tag] = row else {
            panic!("{row:?}")
        };
        let data = replies[reply.as_u64().unwrap() as usize].as_str().map(|data| bytes(&data.into()));
        let good = replies[1].as_str().map(|data| bytes(&data.into()));
        let is_redirect = sent.as_array().unwrap().len() == 2;
        let engine = Engine::start([data].into_iter().chain(is_redirect.then_some(good)).collect());
        let base = engine.base.clone();
        let host = base.strip_prefix("http://").unwrap();
        let more_headers = more_headers.as_object().unwrap();
        let more_headers: Vec<(&str, &str)> =
            more_headers.iter().map(|(name, value)| (name.as_str(), value.as_str().unwrap())).collect();
        let request = Request {
            body: request::Body::Json(Some(body)),
            headers: &more_headers,
            ..Request::new(&base, route.as_str().unwrap(), method.as_str().unwrap().parse().unwrap())
        };
        let mut etag = text(tag);
        let got = result_of(request.send_with_token(token.as_str().unwrap(), Some(&mut etag)));
        let got_requests = engine.received().into_iter().map(|request| {
            let headers = request.headers.into_iter().map(|(name, value)| (name, value.replace(host, "HOST").into()));
            let body: String = request.body.iter().map(|byte| format!("{byte:02x}")).collect();
            json!([request.line, Value::Object(headers.collect()), body])
        });
        let wanted_requests = sent
            .as_array()
            .unwrap()
            .iter()
            .map(|request| json!([request[0], headers[request[1].as_u64().unwrap() as usize], request[2]]));
        vec![
            (got_requests.collect(), wanted_requests.collect()),
            (got.clone().ok().unwrap_or_default(), result.clone()),
            (got.err().into(), error.clone()),
            (etag.into(), new_tag.clone()),
        ]
    });
}

#[test]
fn engine_stop_sends_the_token_and_keeps_the_server_error() {
    let route = "/api/engine/stop";
    let (result, request) = exchange(route, Method::POST, 200, r#"{"stopping": true}"#);
    assert_eq!(result, Ok(json!({ "stopping": true })));
    assert_eq!(request.headers["x-asb-source-token"], TOKEN);
    assert_eq!(request.headers["origin"], format!("http://{}", request.headers["host"]));
    assert_eq!(request.body, b"{}");
    let text = "Use the current ASB source token to stop ASB.";
    assert_eq!(error_of(route, Method::POST, 403, &json!({ "error": text }).to_string()), text);
    let lost = "Cannot load or change ASB. Check that ASB is running, then try again.";
    assert_eq!(closed_error(route, Method::POST), lost);
}

#[test]
fn remote_chat_responses() {
    let (result, _) = exchange("/api/threads/member/message", Method::POST, 200, r#"{"sent":true}"#);
    assert_eq!(result, Ok(json!({ "sent": true })));
    let failed = r#"{"error":"Member error"}"#;
    assert_eq!(error_of("/api/threads/member/message", Method::POST, 503, failed), MESSAGE_FAILED);
    assert_eq!(closed_error("/api/threads/member/message", Method::POST), MESSAGE_FAILED);
    assert_eq!(error_of("/api/threads/member/message", Method::POST, 409, failed), "Member error");
    assert_eq!(error_of("/api/threads/member/chat", Method::GET, 404, failed), CHAT_NONE);
    assert_eq!(error_of("/api/threads/member/chat", Method::GET, 503, failed), "Cannot load the chat. Retrying.");
}

#[test]
fn session_routes_show_the_reason_of_the_engine() {
    let launcher = "Cannot open this session. Check the app link handler, then try again.";
    let change = "Cannot change this session. Refresh the session list, then try again.";
    let cases = [
        (
            "/api/threads/a/open",
            500,
            r#"{"error":"Failed to open thread","detail":"The app launcher must be an existing executable app file."}"#,
            "Cannot open this session: The app launcher must be an existing executable app file.",
        ),
        (
            "/api/threads/b/open",
            404,
            r#"{"error":"Thread not found"}"#,
            "Cannot open this session. Refresh the session list, then try again.",
        ),
        (
            "/api/threads/c/discard",
            400,
            r#"{"error":"Mark read when done does not work on a session on another machine."}"#,
            "Mark read when done does not work on a session on another machine.",
        ),
        ("/api/threads/d/open", 500, "", launcher),
        ("/api/threads/e/open", 500, r#"{"error":"Failed to open thread","detail":7}"#, launcher),
        ("/api/threads/f/discard", 400, r#"{"detail":"x"}"#, change),
        ("/api/threads/g/open", 500, r#"{"detail":""}"#, launcher),
        ("/api/threads/h/discard", 500, r#"{"error":"Not this text."}"#, change),
    ];
    for (route, status, body, text) in cases {
        assert_eq!(error_of(route, Method::POST, status, body), text, "{route}");
    }
}

#[test]
fn requests_ask_for_gzip_and_read_a_gzip_reply() {
    let body = json!({ "threads": [{ "id": "made-up", "title": "Made-up session" }] });
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(body.to_string().as_bytes()).unwrap();
    let zipped = encoder.finish().unwrap();
    let gzip_reply = |data: &[u8]| {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nETag: \"made-up\"\r\nContent-Length: {}\r\n\r\n",
            data.len()
        );
        Some([head.as_bytes(), data].concat())
    };
    let engine = Engine::start(vec![
        gzip_reply(&zipped),
        reply(200, &body.to_string()),
        gzip_reply(&zipped[..zipped.len() - 12]),
    ]);
    let base = engine.base.clone();
    let get =
        |route: &str, etag: Option<&mut Option<String>>| result_of(request_json(&base, route, Method::GET, None, etag));
    let mut etag = None;
    assert_eq!(get("/api/dashboard", Some(&mut etag)), Ok(body.clone()));
    assert_eq!(etag.as_deref(), Some("\"made-up\""));
    assert_eq!(get("/api/sources", None), Ok(body));
    assert!(get("/api/dashboard?broken=1", None).unwrap_err().starts_with("Cannot load sessions."));
    assert!(engine.received().iter().all(|request| request.headers["accept-encoding"] == "gzip"));
}

#[test]
fn answer_route_gives_the_code_and_engine_text() {
    let route = "/api/threads/m%3Ax/answer";
    let engine = Engine::start(vec![
        reply(200, r#"{"answered": true}"#),
        reply(409, r#"{"error": "Replaced by a newer request."}"#),
        reply(404, r#"{"error": "Route is not available."}"#),
        reply(200, r#"{"answered": false}"#),
    ]);
    let body = json!({ "requestId": "a".repeat(32), "decision": "allow" });
    let results: Vec<_> =
        (0..4).map(|_| result_of(request_json(&engine.base, route, Method::POST, Some(&body), None))).collect();
    let wanted = [
        Ok(json!({ "answered": true })),
        Err("409:Replaced by a newer request.".to_owned()),
        Err("404:Route is not available.".into()),
        Err("0:".into()),
    ];
    assert_eq!(results, wanted);
    for request in engine.received() {
        assert_eq!(py::json_loads_bytes(&request.body), Ok(body.clone()));
    }
    assert_eq!(answer_outcome(Some("0:"), false), AnswerOutcome::Error(ANSWER_NOT_TAKEN.into()));
    assert_eq!(
        CardStatus::of_approval(AnswerOutcome::Text("Approval dialog not found.".into())),
        CardStatus::Text("Approval dialog not found.".into())
    );
}

/// The routes with a token, without one, and with `Origin` (`agent_token_routing...`, `usage_routes_...`, `phone_and_service_http_...`,
/// `machine_group_http_...`, `bridge_http_...`, and `source_token_header_...` of the baseline).
#[test]
fn agent_token_routing_and_optional_conditional_headers() {
    let (get, post) = (Method::GET, Method::POST);
    let cases = [
        ("/api/agent/status", &get, true),
        ("/api/agent/ui", &post, true),
        ("/api/agent/status?fresh=1", &get, true),
        ("/api/agentx/status", &get, false),
    ];
    check_token(&cases);
    let headers = [("If-Match", "\"made-up\"")];
    let engine = Engine::start(vec![reply(200, r#"{"changed": true}"#)]);
    let request = Request { headers: &headers, ..Request::new(&engine.base, "/api/sources", Method::POST) };
    assert_eq!(result_of(request.send_with_token(TOKEN, None)), Ok(json!({ "changed": true })));
    let received = engine.received().remove(0);
    assert_eq!((&*received.headers["if-match"], &*received.headers["x-asb-source-token"]), ("\"made-up\"", TOKEN));
}

fn check_token(cases: &[(&str, &Method, bool)]) {
    for (route, method, has_token) in cases {
        let (result, request) = exchange(route, (*method).clone(), 200, r#"{"changed": true, "ok": false}"#);
        assert_eq!(result, Ok(json!({ "changed": true, "ok": false })), "{route}");
        assert_eq!(
            request.headers.get("x-asb-source-token").map(String::as_str),
            has_token.then_some(TOKEN),
            "{route}"
        );
        let origin = format!("http://{}", request.headers["host"]);
        assert_eq!(request.headers.get("origin"), (*method == Method::POST).then_some(&origin), "{route}");
    }
}

fn check_time_limits(cases: &[(&str, Method, u64)]) {
    for (route, method, seconds) in cases {
        let request = Request::new("http://127.0.0.1:1", route, method.clone());
        assert_eq!(request.time_limit(), Duration::from_secs(*seconds), "{method} {route}");
    }
}

#[test]
fn usage_routes_send_the_token_need_no_changed_and_use_their_timeouts_and_texts() {
    let cases = [
        ("/api/usage/backup", Method::GET, 15),
        ("/api/usage/backup/settings", Method::POST, 15),
        ("/api/usage/backup/now", Method::POST, 120),
        ("/api/usage/export", Method::GET, 120),
        ("/api/usage/import", Method::POST, 120),
        ("/api/usage/export", Method::POST, 15),
        ("/api/usage/backup/now", Method::GET, 15),
    ];
    check_time_limits(&cases);
    for (route, method, _) in cases {
        let (result, request) = exchange(route, method, 200, r#"{"enabled": false}"#);
        assert_eq!(result, Ok(json!({ "enabled": false })), "{route}");
        assert_eq!(request.headers["x-asb-source-token"], TOKEN);
    }
    check_token(&[("/api/usagex", &Method::GET, false)]);
    let lost = "Cannot load or change usage backups. Check that ASB is running, then try again.";
    let route = "/api/usage/backup/settings";
    let fail = |status, body| error_of(route, Method::POST, status, body);
    assert_eq!(fail(400, r#"{"error":"This folder does not exist."}"#), "This folder does not exist.");
    let old = "This ASB engine has no usage backups. Update ASB, then try again.";
    assert_eq!(fail(404, r#"{"error":"Not found."}"#), old);
    assert_eq!(fail(500, "not json"), lost);
    assert_eq!(closed_error("/api/usage/backup", Method::GET), lost);
}

#[test]
fn phone_and_service_http_headers_success_and_errors() {
    let (get, post) = (Method::GET, Method::POST);
    check_token(&[
        ("/api/phone", &get, true),
        ("/api/phone?force=1", &get, true),
        ("/api/phone/files", &get, true),
        ("/api/phone/settings", &post, true),
        ("/api/phone/pairing", &post, true),
        ("/api/phone/files/delete", &post, true),
        ("/api/phone/devices/a/revoke", &post, true),
        ("/api/phone/devices/012345abcdef/permissions", &post, true),
        ("/api/service", &get, true),
        ("/api/phonex", &get, false),
        ("/api/servicex", &get, false),
        ("/api/threads/a/pin", &get, false),
    ]);
    for route in ["/api/phone/settings", "/api/service"] {
        let text = "Choose a private address.";
        assert_eq!(error_of(route, Method::POST, 400, r#"{"error":"Choose a private address."}"#), text);
    }
    let text = "Cannot change this session. Refresh the session list, then try again.";
    assert_eq!(error_of("/api/threads/a/pin", Method::POST, 200, "{}"), text);
}

#[test]
fn machine_group_http_token_replies_errors_and_timeouts() {
    let cases = [
        ("/api/group", Method::GET, 15),
        ("/api/group/invite", Method::POST, 15),
        ("/api/group/remove", Method::POST, 15),
        ("/api/group/join", Method::POST, 30),
        ("/api/group/leave", Method::POST, 30),
        ("/api/group/update", Method::POST, 90),
        ("/api/groupx", Method::GET, 15),
    ];
    check_time_limits(&cases);
    for (route, method, _) in cases {
        let (result, request) = exchange(route, method, 200, r#"{"groupId": ""}"#);
        assert_eq!(result, Ok(json!({ "groupId": "" })), "{route}");
        assert_eq!(request.headers.contains_key("x-asb-source-token"), route != "/api/groupx", "{route}");
    }
    let taken = "This name is taken.";
    for (payload, text) in [
        (r#"{"error":"This name is taken.","suggestion":"laptop-2"}"#, "This name is taken. Try the name laptop-2."),
        (r#"{"error":"This name is taken.","suggestion":"-bad name"}"#, taken),
        (r#"{"error":"This name is taken.","suggestion":7}"#, taken),
        (r#"{"suggestion":"laptop-2"}"#, MACHINE_GROUP_LOST),
    ] {
        assert_eq!(error_of("/api/group/join", Method::POST, 409, payload), text);
    }
    // The Machines page compares this text while this machine updates.
    assert_eq!(closed_error("/api/group", Method::GET), MACHINE_GROUP_LOST);
}

#[test]
fn bridge_http_token_timeout_success_and_error_texts() {
    let (get, post) = (Method::GET, Method::POST);
    check_token(&[
        ("/api/bridge", &get, false),
        ("/api/bridge?refresh=1", &get, false),
        ("/api/bridge/install", &post, true),
        ("/api/bridge/other", &post, true),
    ]);
    check_time_limits(&[
        ("/api/bridge", get.clone(), 15),
        ("/api/bridge/install", post.clone(), 420),
        ("/api/bridge/other", post.clone(), 15),
    ]);
    for status in [400, 404, 409] {
        let text = error_of("/api/bridge/install", Method::POST, status, r#"{"error":"Install failed."}"#);
        assert_eq!(text, "Install failed.");
    }
    let lost = "Cannot load or change ASB Bridge. Check that ASB is running, then try again.";
    assert_eq!(closed_error("/api/bridge", Method::GET), lost);
    assert_eq!(error_of("/api/bridge", Method::GET, 200, "x"), lost);
}

#[test]
fn source_http_errors_keep_server_validation_and_post_origin() {
    let body = r#"{"error":"This session store is already registered."}"#;
    let (result, request) = exchange("/api/sources", Method::POST, 400, body);
    assert_eq!(result.unwrap_err(), "This session store is already registered.");
    assert_eq!(request.headers["origin"], format!("http://{}", request.headers["host"]));
    assert_eq!(request.headers["content-type"], "application/json");
}

/// The part without the thread and its dispatch.
#[test]
fn incomplete_http_responses_dispatch_sanitized_failure_and_release_client_latches() {
    let cut = |status: u16| {
        Some(format!("HTTP/1.1 {status} Made-up\r\nContent-Length: 100\r\n\r\nSYNTHETIC_PRIVATE_BODY").into_bytes())
    };
    for (route, reply, text) in [
        ("/api/dashboard", cut(200), "Cannot load sessions. Check that ASB is running, then refresh."),
        (
            "/api/dashboard",
            Some(b"SYNTHETIC_PRIVATE_STATUS\r\n\r\n".to_vec()),
            "Cannot load sessions. Check that ASB is running, then refresh.",
        ),
        ("/api/sources", cut(400), "Cannot load or change profiles. Check that ASB is running, then try again."),
    ] {
        let engine = Engine::start(vec![reply]);
        let result = result_of(Request::new(&engine.base, route, Method::GET).send_with_token("", None));
        assert_eq!(result.unwrap_err(), text);
    }
}

#[test]
fn source_token_header_only_on_source_posts_with_a_token() {
    let (get, post) = (Method::GET, Method::POST);
    check_token(&[
        ("/api/sources", &post, true),
        ("/api/sources/one/remove", &post, true),
        ("/api/sources", &get, false),
        ("/api/dashboard", &get, false),
        ("/api/sourcesx", &post, false),
        ("/api/threads/a/pin", &post, false),
    ]);
    let engine = Engine::start(vec![reply(200, r#"{"changed": true}"#)]);
    result_of(Request::new(&engine.base, "/api/sources", Method::POST).send_with_token("", None)).unwrap();
    assert!(!engine.received()[0].headers.contains_key("x-asb-source-token"));
    assert!(!closed_error("/api/sources", Method::POST).contains(TOKEN));
}

/// The part without the thread of the refresh.
#[test]
fn dashboard_tag_is_sent_only_for_dashboard_reads_and_304_is_not_an_error() {
    let tagged = || Some(b"HTTP/1.1 200 OK\r\nETag: \"b\"\r\nContent-Length: 17\r\n\r\n{\"changed\": true}".to_vec());
    for (route, method, tag, is_sent) in [
        ("/api/dashboard", Method::GET, Some("\"a\""), true),
        ("/api/dashboard?force=1", Method::GET, Some("\"a\""), true),
        ("/api/dashboard", Method::GET, None, false),
        ("/api/sources", Method::GET, Some("\"a\""), false),
        ("/api/dashboard", Method::POST, Some("\"a\""), false),
    ] {
        let engine = Engine::start(vec![tagged()]);
        let mut etag = tag.map(str::to_owned);
        result_of(request_json(&engine.base, route, method, None, Some(&mut etag))).unwrap();
        assert_eq!(etag.as_deref(), Some("\"b\""));
        assert_eq!(engine.received()[0].headers.get("if-none-match").map(String::as_str), tag.filter(|_| is_sent));
    }
    let engine = Engine::start(vec![reply(200, "{}"), reply(304, ""), reply(304, "")]);
    let get = |etag: Option<&mut Option<String>>| request_json(&engine.base, "/api/dashboard", Method::GET, None, etag);
    let mut etag = Some("\"a\"".to_owned());
    get(Some(&mut etag)).unwrap();
    assert_eq!(etag, None);
    let mut etag = Some("\"a\"".to_owned());
    assert_eq!(get(Some(&mut etag)), Ok(Reply::NotModified));
    assert_eq!(etag.as_deref(), Some("\"a\""));
    // Without a tag in the request, a 304 is a failure.
    assert!(get(None).is_err());
}

#[test]
fn activity_routes_name_the_system_reason_and_an_old_engine() {
    let lines = "The ASB engine does not answer.\nStart it in a terminal:\n";
    let route = "/api/activity/messages?period=7d";
    assert!(closed_error(route, Method::GET).starts_with(lines));
    // The text of the system follows the locale, which the tests of `py` change.
    #[cfg(unix)]
    super::local_time::in_zone("UTC", "net::activity_routes_name_the_system_reason_and_an_old_engine", || {
        assert_eq!(closed_error(route, Method::GET), format!("{lines}Connection refused"));
    });
    let old = "This ASB engine has no activity data. Update ASB, then try again.";
    assert_eq!(error_of(route, Method::GET, 404, "{}"), old);
}

/// Python gives this error to the caller too, but not as the text of a route.
#[test]
fn a_reply_that_is_nested_too_deep_is_an_error() {
    let body = format!(r#"{{"threads":{}{}}}"#, "[".repeat(20_000), "]".repeat(20_000));
    let text = error_of("/api/dashboard", Method::GET, 200, &body);
    assert!(text.starts_with("maximum recursion depth exceeded"), "{text}");
}

/// The engine closes the connection before it reads the request, so the system has an error in place of an end.
#[cfg(unix)]
#[test]
fn a_connection_that_the_engine_resets_gives_the_reason_of_the_system() {
    let test = "net::a_connection_that_the_engine_resets_gives_the_reason_of_the_system";
    super::local_time::in_zone("UTC", test, || {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        // A stream that closes with data that nobody read resets the connection.
        let engine = thread::spawn(move || listener.accept().unwrap().0.peek(&mut [0]).unwrap());
        let error = result_of(request_json(&base, "/api/activity/usage", Method::GET, None, None)).unwrap_err();
        engine.join().unwrap();
        assert_eq!(error, format!("{}\nConnection reset by peer", request::ACTIVITY_NO_ENGINE));
    });
}

/// The results of `request_json` of 1.26.0 on Python 3.13, for addresses that `local_base_url` takes. Nothing listens on port 1.
#[cfg(unix)]
#[test]
fn an_address_that_was_typed_by_hand_gives_the_error_of_python() {
    super::local_time::in_zone("UTC", "net::an_address_that_was_typed_by_hand_gives_the_error_of_python", || {
        let no_engine = |reason: &str| format!("{}\n{reason}", request::ACTIVITY_NO_ENGINE);
        let not_valid = "Cannot load the activity. Check that ASB is running, then try again.".to_owned();
        let refused = no_engine("Connection refused");
        for (base, wanted) in [
            ("HTTP://127.0.0.1:1", &refused),
            (" http://127.0.0.1:1", &refused),
            ("http://127.0.0.1:0001", &refused),
            ("http://127.0.0.1:1?", &refused),
            ("http://127.0.0.1:1#", &refused),
            ("http://127.0.0.1:\t1", &refused),
            ("http://127.0.0.1:1\t", &refused),
            ("http://127.0.0.1:4\t7", &not_valid),
            ("http://127.0.0.1:1\n", &not_valid),
            ("http://127.0.0.1\t:1", &not_valid),
            ("http://127.0\t.0.1:1", &not_valid),
            ("http://@\t127.0.0.1:1", &not_valid),
            ("ht\ttp://127.0.0.1:1", &no_engine("unknown url type: ht\ttp")),
            ("http:/\t/127.0.0.1:1", &no_engine("no host given")),
        ] {
            assert!(asb_board::logic::cards::address::local_base_url(base).is_ok(), "{base:?}");
            let error = result_of(request_json(base, "/api/activity/usage", Method::GET, None, None)).unwrap_err();
            assert_eq!(&error, wanted, "{base:?}");
        }
        // The text of the C library, which can also say that the name service gives no answer.
        for base in ["http://@127.0.0.1:1", "http://:@127.0.0.1:1"] {
            let error = result_of(request_json(base, "/api/activity/usage", Method::GET, None, None)).unwrap_err();
            let texts = ["Name or service not known", "Temporary failure in name resolution"].map(no_engine);
            assert!(texts.contains(&error), "{base}: {error}");
        }
    });
}

/// Python reads the reply after it has sent the complete request.
#[test]
fn an_early_reply_counts_only_when_the_engine_takes_the_complete_request() {
    const REPLY: &[u8] =
        b"HTTP/1.1 403 No\r\nConnection: close\r\nContent-Length: 27\r\n\r\n{\"error\":\"Made-up reason.\"}";
    let body = vec![b'x'; 30_000_000];
    for (route, takes_all, text) in [
        ("/api/usage/import", true, "Made-up reason."),
        ("/api/usage/import", false, "Cannot load or change usage backups. Check that ASB is running, then try again."),
        ("/api/threads/a/message", false, MESSAGE_FAILED),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let engine = thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            stream.peek(&mut [0]).unwrap();
            stream.write_all(REPLY).unwrap();
            // The reply is there long before the end of the request.
            thread::sleep(Duration::from_millis(100));
            if takes_all {
                read_request(&mut stream);
            }
        });
        let request = Request { body: request::Body::Bytes(&body), ..Request::new(&base, route, Method::POST) };
        assert_eq!(result_of(request.send_with_token(TOKEN, None)), Err(text.into()), "{route} {takes_all}");
        engine.join().unwrap();
    }
}

/// The value of the variable keeps its meaning: a token that no header can have stops the request.
#[cfg(unix)]
#[test]
fn a_token_with_bytes_that_are_no_text_sends_no_request() {
    use std::os::unix::ffi::OsStrExt;
    let token = std::ffi::OsStr::from_bytes(b"made-up\xe9");
    let test = "net::a_token_with_bytes_that_are_no_text_sends_no_request";
    super::local_time::in_process(&[("ASB_SOURCE_TOKEN", token)], test, || {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let error = result_of(request_json(&base, "/api/usage/import", Method::POST, None, None)).unwrap_err();
        assert_eq!(error, "Cannot load or change usage backups. Check that ASB is running, then try again.");
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    });
}

/// `test_the_command_has_no_console_window_on_windows` and `test_the_follow_helper_on_windows_has_no_console_window`: both programs start in the
/// same function, with these flags.
#[test]
fn the_command_and_the_follow_helper_have_no_console_window_on_windows() {
    let flags = [Platform::Windows, Platform::Linux, Platform::MacOs].map(cli::creation_flags);
    assert_eq!(flags, [0x0800_0000, 0, 0]);
}

/// An access violation on Windows, and usual codes.
#[test]
fn an_exit_code_of_windows_has_no_sign() {
    let codes = [0xc000_0005_u32.cast_signed(), 1, 0];
    assert_eq!(codes.map(|code| cli::exit_code(code, Platform::Windows)), [3_221_225_477, 1, 0]);
    assert_eq!(cli::exit_code(-1, Platform::Linux), -1);
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

/// The time limit is for each step: a slow reply that never stops for that long is good.
#[test]
fn each_step_of_a_connection_has_the_time_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let limit = Duration::from_millis(400);
    let engine = thread::spawn(move || {
        let mut stream = listener.accept().unwrap().0;
        read_request(&mut stream);
        for byte in b"HTTP/1.1 204 No\r\n\r\n" {
            thread::sleep(Duration::from_millis(40));
            stream.write_all(&[*byte]).unwrap();
        }
        let mut stream = listener.accept().unwrap().0;
        read_request(&mut stream);
        // The board gives up first.
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    let request = || hyper::Request::get("/").header("host", "made-up").body(Default::default()).unwrap();
    let start = Instant::now();
    let status = runtime().block_on(async {
        Connection::open(&host, limit).await.unwrap().send(request()).await.unwrap().status().as_u16()
    });
    assert_eq!(status, 204);
    assert!(start.elapsed() > limit);
    let start = Instant::now();
    let failure =
        runtime().block_on(async { Connection::open(&host, limit).await.unwrap().send(request()).await.unwrap_err() });
    assert_eq!(failure, Failure::System("timed out".into()));
    assert!((limit..limit * 10).contains(&start.elapsed()));
    engine.join().unwrap();
}

/// `sendall` of Python has one time limit for all the data, also while the engine takes some of it.
#[test]
fn the_complete_request_has_one_time_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let limit = Duration::from_millis(400);
    let engine = thread::spawn(move || {
        let mut stream = listener.accept().unwrap().0;
        while stream.read(&mut [0; 200_000]).is_ok_and(|length| length > 0) {
            thread::sleep(Duration::from_millis(20));
        }
    });
    let body = http_body_util::Full::new(vec![b'x'; 60_000_000].into());
    let request = hyper::Request::post("/").header("host", "made-up").body(body).unwrap();
    let start = Instant::now();
    let failure =
        runtime().block_on(async { Connection::open(&host, limit).await.unwrap().send(request).await.unwrap_err() });
    assert_eq!(failure, Failure::System("timed out".into()));
    assert!((limit..limit * 5).contains(&start.elapsed()));
    engine.join().unwrap();
}

#[cfg(unix)]
mod commands {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    use asb_board::net::cli;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    /// A made-up `asb` program: a shell script with a first argument, as the prefix of a command.
    struct Program {
        folder: TempDir,
        prefix: Vec<String>,
    }

    impl Program {
        fn new(script: &str) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let file = folder.path().join("asb");
            std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
            // The shell reads the file, so a new file that another test process still has open is no problem.
            let prefix = vec!["/bin/sh".into(), file.to_str().unwrap().into()];
            Self { folder, prefix }
        }

        fn connector(&self) -> Result<Value, String> {
            cli::connector_command(&self.prefix, &["list"])
        }

        fn file(&self, name: &str) -> String {
            std::fs::read_to_string(self.folder.path().join(name)).unwrap()
        }
    }

    /// `<name>: <the bytes>` for a script: the program gives them on its output.
    fn printing(output: &[u8], code: i32, error: &str) -> Program {
        let octal: String = output.iter().map(|byte| format!("\\{byte:03o}")).collect();
        Program::new(&format!("printf '{octal}'\nprintf '{error}' >&2\nexit {code}"))
    }

    #[test]
    fn the_command_runs_the_connector_with_json_and_one_timeout_for_each_command() {
        let program =
            Program::new(r#"cd "$(dirname "$0")"; printf '%s\n' "$@" > args; cat > input; printf '{"accounts": []}'"#);
        let result = cli::connector_command(&program.prefix, &["check", "--name", "work"]);
        assert_eq!(result, Ok(json!({ "accounts": [] })));
        assert_eq!((&*program.file("args"), &*program.file("input")), ("connector\ncheck\n--name\nwork\n--json\n", ""));
        for (arguments, seconds) in [
            (["check", "--name"], 15),
            (["url", "--name"], 10),
            (["list", ""], 10),
            (["tunnel", "status"], 10),
            (["tunnel", "setup"], 600),
            (["tunnel", "stop"], 45),
        ] {
            assert_eq!(cli::connector_timeout(&arguments), Duration::from_secs(seconds), "{arguments:?}");
        }
        assert_eq!(cli::connector_timeout(&["check"]), Duration::from_secs(15));
    }

    #[test]
    fn a_failed_command_shows_its_stderr_line_and_a_bad_reply_never_shows_the_output() {
        let secret = b"https://pc.example.net/mcp/0123456789abcdef";
        let error = |output: &[u8], code, error: &str| printing(output, code, error).connector().unwrap_err();
        assert_eq!(error(secret, 1, "asb connector: no such account\\nmore\\n"), "asb connector: no such account");
        assert_eq!(error(secret, 2, ""), "The connector command ended with code 2.");
        assert_eq!(error(b"{}", 1, " \\n"), "The connector command ended with code 1.");
        assert_eq!(error(b"", 1, &("x".repeat(301) + "\\n")), "x".repeat(300));
        // A cut character shows as U+FFFD.
        assert_eq!(error(b"", 1, &("x".repeat(299) + "é\\n")), "x".repeat(299) + "\u{fffd}");
        for output in [&b""[..], secret, b"\xff\xfe", b"[1]", b"\"text\"", &b"[".repeat(5000)] {
            assert_eq!(error(output, 0, "text"), "The connector response is not valid.");
        }
        let long = |count: usize| {
            Program::new(&format!("printf '{{}}'; head -c {count} /dev/zero | tr '\\0' ' '; exec sleep 5"))
        };
        let start = Instant::now();
        assert_eq!(long(65535).connector().unwrap_err(), "The connector response is too large.");
        assert!(start.elapsed() < Duration::from_secs(4));
        let full = Program::new("printf '{}'; head -c 65534 /dev/zero | tr '\\0' ' '");
        assert_eq!(full.connector(), Ok(json!({})));
        let no_program = Err("ASB did not get the Node path from its launcher.".to_owned());
        assert_eq!(cli::connector_command(&[], &["list"]), no_program);
        assert_eq!(printing(b"", 0, "").connector_with("a\0b"), "embedded null byte");
        assert_eq!(
            Program::new("kill -TERM $$").connector().unwrap_err(),
            "The connector command ended with code -15."
        );
    }

    /// In a process of its own, because the text of the system follows the locale, which the tests of `py` change.
    #[test]
    fn a_program_that_does_not_exist_gives_the_error_of_the_system() {
        let test = "net::commands::a_program_that_does_not_exist_gives_the_error_of_the_system";
        super::super::local_time::in_zone("UTC", test, || {
            let missing = cli::connector_command(&["/made-up/it's".into()], &["list"]).unwrap_err();
            assert_eq!(missing, r#"[Errno 2] No such file or directory: "/made-up/it's""#);
        });
    }

    /// A damaged program: the shell must not run it. In a process of its own, where no other test holds the new file open.
    #[test]
    fn a_program_with_no_valid_format_is_an_error_and_no_shell_script() {
        let test = "net::commands::a_program_with_no_valid_format_is_an_error_and_no_shell_script";
        super::super::local_time::in_zone("UTC", test, || {
            let folder = tempfile::tempdir().unwrap();
            let file = folder.path().join("asb").to_str().unwrap().to_owned();
            for (content, reason) in [
                ("", "[Errno 8] Exec format error"),
                ("printf '{}'\n", "[Errno 8] Exec format error"),
                ("\u{7f}ELF", "[Errno 8] Exec format error"),
                ("#!/made-up/shell\n", "[Errno 2] No such file or directory"),
            ] {
                std::fs::write(&file, content).unwrap();
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
                let wanted = format!("{reason}: '{file}'");
                let prefix = [file.clone()];
                assert_eq!(cli::connector_command(&prefix, &["list"]), Err(wanted.clone()), "{content}");
                assert_eq!(cli::follow_engine(&prefix, "{}"), Err(wanted), "{content}");
            }
            std::fs::write(&file, "#!/bin/sh\nprintf '[\"%s\"]' \"$*\" | sed 's/.*/{\"a\":&}/'\n").unwrap();
            let result = cli::connector_command(&[file, "first".into()], &["list"]);
            assert_eq!(result, Ok(json!({ "a": ["first connector list --json"] })));
        });
    }

    /// The parent of the board can ignore SIGCHLD (`trap '' CHLD`). The system then keeps no exit status, and Python takes 0 for it.
    #[test]
    fn a_board_that_ignores_the_end_of_programs_starts_them_too() {
        let test = "net::commands::a_board_that_ignores_the_end_of_programs_starts_them_too";
        super::super::local_time::in_zone("UTC", test, || {
            // It installs no handler, and this process has no other test.
            #[allow(unsafe_code)]
            unsafe {
                libc::signal(libc::SIGCHLD, libc::SIG_IGN)
            };
            let folder = tempfile::tempdir().unwrap();
            let file = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
            std::fs::write(file("closed"), "x").unwrap();
            std::fs::set_permissions(file("closed"), std::fs::Permissions::from_mode(0o600)).unwrap();
            for (name, reason) in
                [("missing", "[Errno 2] No such file or directory"), ("closed", "[Errno 13] Permission denied")]
            {
                let prefix = [file(name)];
                let wanted = format!("{reason}: '{}'", prefix[0]);
                assert_eq!(cli::connector_command(&prefix, &["list"]), Err(wanted.clone()));
                assert_eq!(cli::follow_engine(&prefix, "{}"), Err(wanted));
            }
            assert_eq!(printing(b"{\"a\":1}", 0, "").connector(), Ok(json!({ "a": 1 })));
            assert_eq!(printing(b"{\"a\":1}", 3, "made-up").connector(), Ok(json!({ "a": 1 })));
            let failed = printing(b"", 3, "made-up");
            assert_eq!(failed.connector().unwrap_err(), "The connector response is not valid.");
            assert_eq!(cli::follow_engine(&failed.prefix, "{}"), Ok(Vec::new()));
            let slow = Program::new("exec sleep 20");
            let result = cli::cli_json_command(&slow.prefix, "features", &[], Duration::from_secs(1), "features", true);
            assert_eq!(result.unwrap_err(), "The features did not answer in 1 s.");
        });
    }

    /// A script with open files starts the board (`exec 40<file`).
    #[test]
    fn a_program_gets_no_file_of_the_parent_of_the_board() {
        use std::os::fd::AsRawFd;
        let test = "net::commands::a_program_gets_no_file_of_the_parent_of_the_board";
        super::super::local_time::in_zone("UTC", test, || {
            let file = std::fs::File::open("/dev/null").unwrap();
            for number in [16, 40, 41, 300] {
                // The test uses no file with this number.
                #[allow(unsafe_code)]
                let result = unsafe { libc::dup2(file.as_raw_fd(), number) };
                assert_eq!(result, number);
            }
            let program = Program::new(
                r#"for n in 16 40 41 300; do test -e /dev/fd/$n && list="$list $n"; done; printf '{"files": "%s"}' "$list""#,
            );
            assert_eq!(program.connector(), Ok(json!({ "files": "" })));
            assert_eq!(cli::follow_engine(&program.prefix, "{}"), Ok(br#"{"files": ""}"#.to_vec()));
        });
    }

    /// The empty input and the pipes come before the program, so the text does not name it.
    #[test]
    fn a_board_with_no_free_file_number_names_no_program() {
        use std::os::fd::AsRawFd;
        let test = "net::commands::a_board_with_no_free_file_number_names_no_program";
        super::super::local_time::in_zone("UTC", test, || {
            let mut before = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            let set = |limit: &libc::rlimit| {
                // The call only reads `limit`.
                #[allow(unsafe_code)]
                let result = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, limit) };
                assert_eq!(result, 0);
            };
            // The call only writes `before`.
            #[allow(unsafe_code)]
            unsafe {
                libc::getrlimit(libc::RLIMIT_NOFILE, &mut before)
            };
            let first_free = std::fs::File::open("/dev/null").unwrap().as_raw_fd() as libc::rlim_t;
            let prefix = ["/made-up/asb".to_owned()];
            const NO_FILE: &str = "[Errno 24] Too many open files";
            for free in 0..5 {
                set(&libc::rlimit { rlim_cur: first_free + free, ..before });
                let results = (cli::connector_command(&prefix, &["list"]), cli::follow_engine(&prefix, "{}"));
                set(&before);
                let command = if free == 0 { format!("{NO_FILE}: '/dev/null'") } else { NO_FILE.into() };
                assert_eq!(results, (Err(command), Err(NO_FILE.into())), "{free}");
            }
        });
    }

    #[test]
    fn a_program_can_write_more_on_its_stderr_before_it_ends() {
        let program = Program::new("printf '{\"a\": 1}'; exec >&-; echo one >&2; sleep 0.3; echo two >&2 || exit 9");
        assert_eq!(program.connector(), Ok(json!({ "a": 1 })));
    }

    /// The system gives no thread with this stack, as at the limit of tasks. The command still runs, as in the baseline.
    #[test]
    fn a_system_with_no_new_thread_is_an_error() {
        let test = "net::commands::a_system_with_no_new_thread_is_an_error";
        super::super::local_time::in_process(&[("RUST_MIN_STACK", "1000000000000000".as_ref())], test, || {
            let program = Program::new(r#"cd "$(dirname "$0")"; echo ran > ran"#);
            assert_eq!(program.connector().unwrap_err(), "can't start new thread");
            assert_eq!(program.file("ran"), "ran\n");
            // No wait for the helper.
            let slow = Program::new("exec sleep 5");
            let start = Instant::now();
            assert_eq!(cli::follow_engine(&slow.prefix, "").unwrap_err(), "can't start new thread");
            assert!(start.elapsed() < Duration::from_secs(4));
        });
    }

    /// An object of the JSON reader stands for such a number.
    #[test]
    fn a_number_that_python_reads_is_no_object() {
        for output in ["NaN", "-Infinity", "123456789012345678901234567890"] {
            let program = printing(output.as_bytes(), 0, "");
            assert_eq!(program.connector().unwrap_err(), "The connector response is not valid.");
            let result = cli::features_command(&program.prefix, &["list"]);
            assert_eq!(result.unwrap_err(), "The features response is not valid.");
        }
    }

    impl Program {
        fn connector_with(&self, argument: &str) -> String {
            cli::connector_command(&self.prefix, &[argument]).unwrap_err()
        }
    }

    #[test]
    fn the_command_ends_and_says_so_when_the_timer_kills_the_child_process() {
        // It has given a good reply, which does not count.
        let program = Program::new("printf '{}'; exec sleep 20");
        let start = Instant::now();
        let limit = Duration::from_secs(1);
        let result = cli::cli_json_command(&program.prefix, "connector", &["list"], limit, "connector", false);
        assert_eq!(result.unwrap_err(), "The connector did not answer in 1 s.");
        assert!((limit..limit * 8).contains(&start.elapsed()));
        // The output is closed, and the program still runs.
        let program = Program::new("exec sleep 20 >&- 2>&-");
        let result = cli::cli_json_command(&program.prefix, "features", &[], limit, "features", true);
        assert_eq!(result.unwrap_err(), "The features did not answer in 1 s.");
    }

    #[test]
    fn a_failed_command_gives_its_json_object_only_when_asked() {
        let failed =
            json!({ "results": [{ "id": "panel", "result": "failed", "detail": "GNOME Shell is not running." }] });
        let program = printing(failed.to_string().as_bytes(), 1, "asb features: panel failed\\n");
        let run = |json_on_error| {
            let limit = Duration::from_secs(60);
            let arguments = ["add", "panel"];
            cli::cli_json_command(&program.prefix, "features", &arguments, limit, "features", json_on_error)
        };
        assert_eq!(run(true), Ok(failed.clone()));
        assert_eq!(run(false).unwrap_err(), "asb features: panel failed");
        let result = cli::features_command(&program.prefix, &["add", "panel"]);
        assert_eq!(result, Ok(failed));
        let list = printing(b"[]", 1, "asb features: panel failed\\n");
        assert_eq!(cli::features_command(&list.prefix, &["add"]).unwrap_err(), "asb features: panel failed");
    }

    #[test]
    fn the_follow_helper_gets_the_request_and_gives_the_start_of_its_output() {
        let program = Program::new(
            r#"cd "$(dirname "$0")"; printf '%s\n' "$@" > args; cat > input; printf '{"state":"alive"}\n'"#,
        );
        let output = cli::follow_engine(&program.prefix, r#"{"pid":7}"#).unwrap();
        assert_eq!(cli::follow_reply(&output), Ok(cli::FollowReply::Alive));
        assert_eq!((&*program.file("args"), &*program.file("input")), ("--follow\n", "{\"pid\":7}\n"));
        // A helper that does not read its input is no error.
        let long = Program::new("exec <&-; head -c 4100 /dev/zero");
        assert_eq!(cli::follow_engine(&long.prefix, &"x".repeat(1 << 20)).unwrap().len(), 4097);
        let failed = Program::new("exit 3");
        assert_eq!(cli::follow_engine(&failed.prefix, "").unwrap_err(), "The follow helper ended with code 3.");
        let slow = Program::new("exec sleep 20");
        let result = cli::follow_engine_with_timeout(&slow.prefix, "", Duration::from_secs(1));
        assert_eq!(result.unwrap_err(), "The follow helper did not answer in 1 s.");
    }
}
