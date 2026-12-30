//! The time limits and the ends of connections, with short limits.

use super::*;
use asb_core::local_http::DEFAULT_BODY_LIMIT;

const SHORT: Duration = Duration::from_millis(100);

/// A slow loopback server: this reply after this time.
fn late(wait: Duration) -> Answer {
    Rc::new(move |_, response| {
        Box::pin(async move {
            tokio::time::sleep(wait).await;
            response.send(Reply::new(200).sized("late")).done().await;
        })
    })
}

#[test]
fn a_slow_body_gets_a_408_that_ends_the_connection() {
    local(async {
        let change =
            Box::new(|options: &mut GatewayOptions| (options.json_body_limit, options.upload_limit) = (SHORT, SHORT));
        let f = fixture(Setup { change, ..Setup::default() }).await;
        f.save(json!({ "message": true })).await.unwrap();
        let token = f.token().await;
        for (path, text) in [
            ("/phone/v1/pair", "Request timed out."),
            ("/phone/v1/threads/x/open", "Request timed out."),
            ("/phone/v1/files", asb_core::phone_files::SLOW_UPLOAD.message),
        ] {
            let mut socket = f.socket().await;
            let head = format!(
                "POST {path} HTTP/1.1\r\nHost: a\r\nAuthorization: Bearer {token}\r\nX-ASB-File-Name: a.txt\r\n"
            );
            socket.write(head + "Content-Length: 10\r\n\r\n{").await;
            let reply = socket.rest().await;
            assert!(reply.starts_with("HTTP/1.1 408 ") && reply.contains(text), "{path} {reply}");
            assert!(reply.to_ascii_lowercase().contains("connection: close"));
        }
        // The slow pairing counts as a failure and the others do not, so the phone is not blocked.
        f.hello(&token).await;
        assert!(f.seen().is_empty());
    });
}

/// A file has its own limit: the engine can need more time for it.
#[test]
fn a_loopback_server_that_does_not_answer_in_time_gives_a_502() {
    local(async {
        let change = Box::new(|options: &mut GatewayOptions| options.proxy_limit = SHORT);
        let f = fixture(Setup { answer: late(SHORT * 4), change, ..Setup::default() }).await;
        f.save(json!({ "message": true })).await.unwrap();
        let token = f.token().await;
        assert_eq!(f.get("/phone/v1/dashboard", &token).await.both(), error(502, "ASB is not answering."));
        let headers = vec![("x-asb-file-name", "a.txt".into())];
        let ask = Ask { method: Some("POST"), token: Some(&token), body: Some(vec![1]), headers, ..Ask::default() };
        let sent = f.ask("/phone/v1/files", ask).await;
        assert_eq!((sent.status, &*sent.text()), (200, "late"));
    });
}

const BIG: usize = 24 * 1024 * 1024;

async fn ask_big_reply(limit: Duration) -> (Fixture, Socket) {
    let bytes = Bytes::from(vec![b'x'; BIG]);
    let answer = answer(move |_| Reply::new(200).sized(bytes.clone()));
    let change = Box::new(move |options: &mut GatewayOptions| options.proxy_limit = limit);
    let f = fixture(Setup { answer, change, ..Setup::default() }).await;
    let token = f.token().await;
    let mut socket = f.socket().await;
    let head = "GET /phone/v1/dashboard HTTP/1.1\r\nHost: a\r\nConnection: close\r\n";
    socket.write(format!("{head}Authorization: Bearer {token}\r\n\r\n")).await;
    (f, socket)
}

#[test]
fn a_phone_that_stops_reading_loses_its_connection() {
    local(async {
        let (_fixture, mut socket) = ask_big_reply(SHORT).await;
        tokio::time::sleep(SHORT * 10).await;
        assert!(socket.rest().await.len() < BIG);
    });
}

#[test]
fn a_phone_that_reads_slowly_gets_the_whole_reply() {
    local(async {
        let limit = Duration::from_secs(1);
        let (_fixture, mut socket) = ask_big_reply(limit).await;
        let (started, mut count, mut part) = (std::time::Instant::now(), 0, vec![0; 64 * 1024]);
        loop {
            match socket.0.read(&mut part).await {
                Ok(0) | Err(_) => break,
                Ok(read) => count += read,
            }
            tokio::time::sleep(Duration::from_millis(4)).await;
        }
        assert!(count >= BIG, "{count}");
        assert!(started.elapsed() > limit, "too fast for this test");
    });
}

/// The app keeps its connections, and sends a GET again when one ended.
#[test]
fn a_connection_stays_after_each_reply_but_one_for_a_body_that_was_not_read() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        let mut socket = f.socket().await;
        let request = |method: &str, path: &str, body: &str| {
            let head = format!("{method} /phone/v1/{path} HTTP/1.1\r\nHost: a\r\nAuthorization: Bearer {token}\r\n");
            format!("{head}Content-Length: {}\r\n\r\n{body}", body.len())
        };
        for (method, path, body, status) in [
            ("GET", "hello", "", 200),
            ("POST", "nothing", "the server reads this away", 404),
            ("POST", "hello", "and this", 405),
            ("POST", "threads/x/mute", "[]", 400),
            ("GET", "hello", "", 200),
        ] {
            socket.write(request(method, path, body)).await;
            let reply = socket.reply().await.unwrap();
            assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{path} {reply}");
        }
        socket.write(request("POST", "threads/x/open", &"x".repeat(DEFAULT_BODY_LIMIT + 1))).await;
        let reply = socket.rest().await;
        assert!(reply.starts_with("HTTP/1.1 413 ") && reply.contains("Request body too large."), "{reply}");
        assert_eq!(f.get("/phone/v1/hello", &token).await.status, 200);
    });
}
