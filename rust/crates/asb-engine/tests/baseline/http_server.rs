//! The HTTP server: raw requests, TLS, clients that leave, large bodies, and the end of a server.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::Write;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use asb_core::js;
use asb_engine::http::{Aborted, Call, Limits, Reply, Response, Server, ServerSettings, Target, send, stream, tls};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::version::TLS12;

use crate::http::{identity, local};

const MS: fn(u64) -> Duration = Duration::from_millis;
const ANY: ([u8; 4], u16) = ([127, 0, 0, 1], 0);

fn get(path: &str) -> Call {
    Call { method: "GET", path: path.into(), headers: Vec::new(), body: None, limits: Limits::default() }
}

fn ports(server: &Server) -> Target {
    Target::loopback(server.address().port())
}

async fn connect(server: &Server, config: ClientConfig) -> std::io::Result<TlsStream<TcpStream>> {
    let stream = TcpStream::connect(server.address()).await?;
    let mut stream =
        TlsConnector::from(Arc::new(config)).connect(ServerName::try_from("localhost").unwrap(), stream).await?;
    // The alert for a client that the server refuses comes after the handshake of the client.
    stream.write_all(b"GET / HTTP/1.1\r\nHost: h\r\n\r\n").await?;
    stream.read_exact(&mut [0; 12]).await?;
    Ok(stream)
}

#[test]
fn the_gateway_takes_only_tls_1_3_and_http_1_1_and_each_client_certificate() {
    local(async {
        let seen = Rc::<RefCell<Vec<Option<String>>>>::default();
        let clients = seen.clone();
        let config = tls::server_config(&identity(&["gateway"])).unwrap();
        let server = Server::listen(ANY.into(), ServerSettings::GATEWAY, Some(config), move |request, response| {
            clients.borrow_mut().push(request.peer.certificate.as_deref().map(tls::fingerprint));
            async { drop(response.send(Reply::new(200))) }
        });
        let server = server.await.unwrap();
        let client = |names: &[&str]| {
            let own = (!names.is_empty()).then(|| identity(names));
            ClientConfig::clone(&tls::pinned_client(own.as_ref()).unwrap())
        };
        let mut usual = client(&[]);
        usual.alpn_protocols = vec![b"http/1.1".to_vec()];
        let stream = connect(&server, usual).await.unwrap();
        assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
        // Nothing checks the certificate: an expired one of nobody.
        connect(&server, client(&["self-expired"])).await.unwrap();
        assert_eq!(connect(&server, client(&["member"])).await.unwrap().get_ref().1.alpn_protocol(), None);
        let mut both = client(&[]);
        both.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        assert_eq!(connect(&server, both).await.unwrap().get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
        let mut http2 = client(&[]);
        http2.alpn_protocols = vec![b"h2".to_vec()];
        assert!(connect(&server, http2).await.is_err());
        #[allow(deprecated)]
        let old = ClientConfig::builder_with_provider(ring::default_provider().into())
            .with_protocol_versions(&[&TLS12])
            .unwrap();
        assert!(
            connect(
                &server,
                old.with_root_certificates(tokio_rustls::rustls::RootCertStore::empty()).with_no_client_auth()
            )
            .await
            .is_err()
        );
        let pin = |name: &str| Some(tls::fingerprint(&identity(&[name]).chain[0]));
        assert_eq!(*seen.borrow(), [None, pin("self-expired"), pin("member"), None]);
    });
}

/// A phone sends its whole file before it reads the reply. The refusal must get to it.
#[test]
fn an_upload_that_is_refused_at_its_start_still_gets_its_reply() {
    local(async {
        let config = tls::server_config(&identity(&["gateway"])).unwrap();
        let server =
            Server::listen(ANY.into(), ServerSettings::GATEWAY, Some(config), |request, response| async move {
                let reply = Reply::new(if request.target == "/close" { 409 } else { 403 }).sized("{}");
                response.send(if request.target == "/close" { reply.header("connection", "close") } else { reply });
            });
        let server = server.await.unwrap();
        for (path, status, stays) in [("/", "403", true), ("/close", "409", false)] {
            let config = ClientConfig::clone(&tls::pinned_client(None).unwrap());
            let mut stream = connect(&server, config).await.unwrap();
            let size = 10 * 1024 * 1024;
            let head = format!("POST {path} HTTP/1.1\r\nHost: h\r\nContent-Length: {size}\r\n\r\n");
            // The rest of the first reply and the second one.
            stream.write_all(head.as_bytes()).await.unwrap();
            // A TLS stream keeps the last bytes when the socket is full, and a read does not send them.
            let sent = match stream.write_all(&vec![b'x'; size]).await {
                Ok(()) => stream.flush().await,
                error => error,
            };
            let mut text = String::new();
            while !text.contains(status) || !text.ends_with("{}") {
                let mut buffer = [0; 1024];
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0, "{text}");
                text += &String::from_utf8_lossy(&buffer[..count]);
            }
            if stays {
                sent.unwrap();
                stream.write_all(b"GET /again HTTP/1.1\r\nHost: h\r\n\r\n").await.unwrap();
                // A write to TLS that a full socket stops is done all the same, and no read sends the rest.
                stream.flush().await.unwrap();
                assert!(stream.read(&mut [0; 1024]).await.unwrap() > 0);
            }
        }
    });
}

#[test]
fn a_client_that_leaves_does_not_stop_the_handler() {
    local(async {
        let steps = Rc::<RefCell<Vec<&str>>>::default();
        let seen = steps.clone();
        let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, move |mut request, response| {
            let seen = seen.clone();
            async move {
                if request.method == "POST" {
                    assert_eq!(request.body.chunk().await.unwrap().unwrap(), "ab");
                    assert_eq!(request.body.chunk().await, Some(Err(Aborted)));
                    seen.borrow_mut().push("aborted");
                    return;
                }
                assert!(!response.is_closed());
                response.closed().await;
                seen.borrow_mut().push("closed");
                tokio::time::sleep(MS(30)).await;
                response.send(Reply::new(200)).done().await;
                seen.borrow_mut().push("ended");
            }
        });
        let server = server.await.unwrap();
        for head in ["GET / HTTP/1.1\r\nHost: h\r\n\r\n", "POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 5\r\n\r\nab"] {
            let mut stream = TcpStream::connect(server.address()).await.unwrap();
            stream.write_all(head.as_bytes()).await.unwrap();
            tokio::time::sleep(MS(30)).await;
            drop(stream);
            tokio::time::sleep(MS(100)).await;
        }
        assert_eq!(*steps.borrow(), ["closed", "ended", "aborted"]);
    });
}

/// As in Node.js: the other requests of the packet get no reply, and their handlers run.
#[test]
fn the_requests_after_the_last_reply_of_a_packet_still_get_to_the_handler() {
    local(async {
        let seen = Rc::<RefCell<Vec<String>>>::default();
        let targets = seen.clone();
        let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, move |request, response| {
            let reply = Reply::new(200).sized("ok");
            response.send(if request.target == "/last" { reply.header("connection", "close") } else { reply });
            targets.borrow_mut().push(request.target.clone());
            async {}
        });
        let server = server.await.unwrap();
        let mut stream = TcpStream::connect(server.address()).await.unwrap();
        let post = |target: &str| format!("POST {target} HTTP/1.1\r\nHost: h\r\nContent-Length: 3\r\n\r\nabc");
        stream.write_all((post("/last") + &post("/next") + &post("/third")).as_bytes()).await.unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).await.unwrap();
        assert_eq!(text.matches("HTTP/1.1 200 OK").count(), 1, "{text}");
        assert_eq!(*seen.borrow(), ["/last", "/next", "/third"]);
    });
}

#[test]
fn a_stream_ends_when_either_side_leaves() {
    local(async {
        let closed = Rc::<Cell<usize>>::default();
        let count = closed.clone();
        let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, move |_, response| {
            let count = count.clone();
            async move {
                let (events, body) = stream();
                response.send(Reply::new(200).header("connection", "keep-alive").stream(body));
                assert!(events.write("one"));
                events.closed().await;
                assert!(!events.write("two"));
                // It must not wait for a client that left.
                events.drained().await;
                count.set(count.get() + 1);
            }
        });
        let server = server.await.unwrap();
        // The reply goes away in the middle of the body: the gateway does this when the phone leaves.
        let mut reply = send(&ports(&server), get("/")).await.unwrap();
        assert_eq!(reply.chunk().await.unwrap().unwrap(), "one");
        assert_eq!(closed.get(), 0);
        drop(reply);
        tokio::time::sleep(MS(50)).await;
        assert_eq!(closed.get(), 1);
        // The server goes away.
        let mut reply = send(&ports(&server), get("/")).await.unwrap();
        reply.chunk().await.unwrap().unwrap();
        server.close_all_connections();
        assert_eq!(reply.chunk().await.unwrap_err().code, "ECONNRESET");
        tokio::time::sleep(MS(50)).await;
        assert_eq!(closed.get(), 2);
    });
}

#[test]
fn a_long_stream_waits_for_its_client() {
    local(async {
        let written = Rc::<Cell<usize>>::default();
        let count = written.clone();
        let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, move |_, response| {
            let count = count.clone();
            async move {
                let (parts, body) = stream();
                response.send(Reply::new(200).stream(body));
                for index in 0..400_u32 {
                    parts.write(vec![index as u8; 64 * 1024]);
                    parts.drained().await;
                    count.set(count.get() + 1);
                }
                parts.end();
            }
        });
        let server = server.await.unwrap();
        let mut reply = send(&ports(&server), get("/")).await.unwrap();
        tokio::time::sleep(MS(200)).await;
        let before = written.get();
        assert!(before < 400, "the server wrote {before} parts with no reader");
        let bytes = reply.bytes(usize::MAX).await.unwrap();
        assert_eq!((bytes.len(), written.get()), (400 * 64 * 1024, 400));
        assert!(bytes.chunks(64 * 1024).enumerate().all(|(index, part)| part.iter().all(|byte| *byte == index as u8)));
    });
}

/// The event stream of the engine does this: it never waits for its client.
#[test]
fn a_stream_that_is_written_at_once_comes_whole() {
    const EVENTS: usize = 60_000;
    local(async {
        let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, |request, response| async move {
            let (parts, body) = stream();
            response.send(Reply::new(200).stream(body));
            if request.target == "/events" {
                for _ in 0..EVENTS {
                    parts.write(vec![b'e'; 200]);
                }
                parts.closed().await;
            }
            for _ in 0..40 {
                parts.write(vec![b'p'; 40_000]);
            }
            parts.end();
        });
        let server = server.await.unwrap();
        let whole = async { send(&ports(&server), get("/")).await.unwrap().bytes(usize::MAX).await.unwrap().len() };
        assert_eq!(timeout(MS(10_000), whole).await, Ok(40 * 40_000));
        let mut reply = send(&ports(&server), get("/events")).await.unwrap();
        // More than the buffers of the system take.
        tokio::time::sleep(MS(200)).await;
        let mut size = 0;
        while size < EVENTS * 200 {
            let part = timeout(MS(10_000), reply.chunk()).await;
            size += part.unwrap_or_else(|_| panic!("the stream stopped after {size} bytes")).unwrap().unwrap().len();
        }
    });
}

/// The gateway waits there before the next file of a phone.
#[test]
fn a_reply_behind_another_one_is_done_when_the_client_leaves() {
    local(async {
        let done = Rc::new(Notify::new());
        let handlers = done.clone();
        let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, move |request, response| {
            let done = handlers.clone();
            async move {
                if request.target == "/hold" {
                    std::future::pending::<()>().await;
                }
                response.send(Reply::new(200).sized("ok")).done().await;
                done.notify_one();
            }
        });
        let server = server.await.unwrap();
        let mut stream = TcpStream::connect(server.address()).await.unwrap();
        stream.write_all(b"GET /hold HTTP/1.1\r\nHost: h\r\n\r\nGET / HTTP/1.1\r\nHost: h\r\n\r\n").await.unwrap();
        assert!(timeout(MS(100), done.notified()).await.is_err());
        drop(stream);
        timeout(MS(5000), done.notified()).await.unwrap();
    });
}

/// Writes `start`, and then `text` with no pause until the server ends the connection, at most for 5 s.
fn send_with_no_pause(server: &Server, start: &'static str, text: &'static str) -> thread::JoinHandle<Duration> {
    let address = server.address();
    thread::spawn(move || {
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        stream.write_all(start.as_bytes()).unwrap();
        let text = text.repeat(1024 * 1024 / text.len());
        let started = Instant::now();
        while started.elapsed() < MS(5000) && stream.write_all(text.as_bytes()).is_ok() {}
        started.elapsed()
    })
}

/// Plays a test with real time limits one more time when it fails: on a busy computer a limit can end first. The output has the texts of both.
fn twice(play: impl Fn()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&play)).is_err() {
        println!("The first play failed. The second one:");
        play();
    }
}

#[test]
fn a_client_that_sends_with_no_pause_still_meets_the_end_of_node() {
    twice(|| {
        local(async {
            let limits = ServerSettings { head_limit: MS(500), request_limit: MS(500), ..ServerSettings::LOOPBACK };
            for (settings, start, text, closes) in [
                (limits, "POST / HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n", "2\r\nab\r\n", false),
                (limits, "", "\r\n", false),
                // The client has its reply, so a server that closes does not wait for it.
                (ServerSettings::LOOPBACK, "GET / HTTP/1.1\r\nHost: h\r\n\r\n", "\r\n", true),
            ] {
                let server = Server::listen(ANY.into(), settings, None, |mut request, response| async move {
                    while let Some(Ok(_)) = request.body.chunk().await {}
                    response.send(Reply::new(200).sized("ok"));
                });
                let server = server.await.unwrap();
                let client = send_with_no_pause(&server, start, text);
                if closes {
                    tokio::time::sleep(MS(300)).await;
                    timeout(MS(3000), server.close()).await.expect("the server closes");
                }
                let elapsed = tokio::task::spawn_blocking(move || client.join().unwrap()).await.unwrap();
                // After the reply 408, the server reads on for one second.
                assert!(elapsed < MS(4000), "{start:?}: {elapsed:?}");
            }
        });
    });
}

/// One request that waits, and many whose replies are ready.
#[test]
fn replies_that_wait_behind_another_one_stop_the_reading() {
    const COUNT: usize = 500;
    const SIZE: usize = 20_000;
    local(async {
        for is_stream in [false, true] {
            let (handled, go_on) = (Rc::<Cell<usize>>::default(), Rc::new(Notify::new()));
            let (count, held) = (handled.clone(), go_on.clone());
            let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, move |request, response| {
                let (count, held) = (count.clone(), held.clone());
                async move {
                    count.set(count.get() + 1);
                    if request.target == "/hold" {
                        held.notified().await;
                    }
                    if is_stream {
                        let (parts, body) = stream();
                        parts.write(vec![b'x'; SIZE / 2]);
                        response.send(Reply::new(200).stream(body));
                        parts.write(vec![b'x'; SIZE / 2]);
                        parts.end();
                    } else {
                        response.send(Reply::new(200).sized(vec![b'x'; SIZE]));
                    }
                }
            });
            let server = server.await.unwrap();
            let (mut reader, mut writer) = TcpStream::connect(server.address()).await.unwrap().into_split();
            let padding = "a".repeat(1000);
            let request = |target: &str| format!("GET {target} HTTP/1.1\r\nHost: h\r\nA: {padding}\r\n\r\n");
            let text = request("/hold") + &request("/").repeat(COUNT);
            let writing =
                tokio::task::spawn_local(async move { writer.write_all(text.as_bytes()).await.map(|()| writer) });
            tokio::time::sleep(MS(300)).await;
            // At most those of the packet that brought the first replies, and of the one before it.
            assert!((2..150).contains(&handled.get()), "{} handlers", handled.get());
            go_on.notify_one();
            let mut size = 0;
            let mut buffer = vec![0; 64 * 1024];
            while size < COUNT * SIZE {
                let read = timeout(MS(10_000), reader.read(&mut buffer)).await;
                size += read.unwrap_or_else(|_| panic!("the replies stopped after {size} bytes")).unwrap();
            }
            writing.await.unwrap().unwrap();
            tokio::time::sleep(MS(50)).await;
            assert_eq!(handled.get(), COUNT + 1);
        }
    });
}

#[test]
fn a_client_that_leaves_after_a_long_body_that_nobody_reads_is_seen() {
    local(async {
        let closed = Rc::new(Notify::new());
        let handlers = closed.clone();
        let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, move |request, response| {
            let closed = handlers.clone();
            async move {
                response.closed().await;
                closed.notify_one();
                drop(request);
            }
        });
        let server = server.await.unwrap();
        for size in [65_536, 70_000, 100_000] {
            let mut stream = TcpStream::connect(server.address()).await.unwrap();
            let head = format!("POST / HTTP/1.1\r\nHost: h\r\nContent-Length: {size}\r\n\r\n");
            stream.write_all((head + &"x".repeat(size)).as_bytes()).await.unwrap();
            tokio::time::sleep(MS(50)).await;
            drop(stream);
            timeout(MS(5000), closed.notified()).await.unwrap_or_else(|_| panic!("{size}"));
        }
    });
}

#[test]
fn a_body_keeps_half_an_emoji_only_in_the_lossless_form() {
    local(async {
        let seen = Rc::<RefCell<Vec<String>>>::default();
        let texts = seen.clone();
        let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, move |mut request, response| {
            let texts = texts.clone();
            async move {
                let text = if request.target == "/lossless" {
                    js::stringify_lossless(&request.body.json_lossless(100).await.unwrap())
                } else {
                    js::stringify(&request.body.json(100).await.unwrap())
                };
                texts.borrow_mut().push(text);
                response.send(Reply::new(200));
            }
        });
        let server = server.await.unwrap();
        for path in ["/", "/lossless"] {
            let call = Call { method: "POST", body: Some(r#"{"text":"a\ud83db"}"#.to_owned().into()), ..get(path) };
            assert_eq!(send(&ports(&server), call).await.unwrap().status, 200);
        }
        assert_eq!(*seen.borrow(), ["{\"text\":\"a\u{fffd}b\"}", r#"{"text":"a\ud83db"}"#]);
    });
}

trait Wire: AsyncRead + AsyncWrite + Unpin {}
impl<T: AsyncRead + AsyncWrite + Unpin> Wire for T {}

/// All that comes until the end of the connection.
async fn rest(mut wire: Box<dyn Wire>) -> String {
    let mut bytes = Vec::new();
    let _ = timeout(MS(5000), wire.read_to_end(&mut bytes)).await.expect("the end of the connection");
    String::from_utf8(bytes).unwrap()
}

#[test]
fn a_raw_request_gets_its_reply_or_a_refusal_and_then_the_end() {
    local(async {
        let limits = ServerSettings { head_limit: MS(500), request_limit: MS(500), ..ServerSettings::LOOPBACK };
        let server = Server::listen(ANY.into(), limits, None, |mut request, response| async move {
            let names = ["host", "authorization", "cookie", "origin"];
            let headers: Vec<_> = names.iter().filter_map(|name| request.header(name)).collect();
            let body = String::from_utf8(request.body.bytes(100).await.unwrap()).unwrap();
            response.send(Reply::new(200).sized(format!("{} {body}", headers.join("|"))));
        });
        let server = server.await.unwrap();
        let twice = "Host: a\r\nHost: b\r\nAuthorization: a\r\nAuthorization: b\r\nCookie: a\r\nCookie: b\r\nOrigin: a\r\nOrigin: b";
        let chunked =
            "Host: h\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\n4\r\ndefg\r\n0\r\n\r\n";
        for (text, status, body) in [
            (format!("GET / HTTP/1.1\r\n{twice}\r\nConnection: close\r\n\r\n"), "200 OK", "a|a|a; b|a, b "),
            (format!("POST / HTTP/1.1\r\n{chunked}"), "200 OK", "h abcdefg"),
            ("HEAD / HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\n".into(), "200 OK", ""),
            ("GET / HTTP/1.0\r\nHost: h\r\n\r\n".into(), "200 OK", "h "),
            ("hello\r\n\r\n".into(), "400 Bad Request", ""),
            (format!("GET / HTTP/1.1\r\n{}\r\n", "a: b\r\n".repeat(3_000)), "431 Request Header Fields Too Large", ""),
            (String::new(), "408 Request Timeout", ""),
        ] {
            let mut stream = TcpStream::connect(server.address()).await.unwrap();
            stream.write_all(text.as_bytes()).await.unwrap();
            let reply = rest(Box::new(stream)).await;
            let (head, got) = reply.split_once("\r\n\r\n").unwrap();
            assert_eq!((head.lines().next().unwrap().split_once(' ').unwrap().1, got), (status, body), "{reply}");
        }
    });
}

#[test]
fn plain_http_on_the_tls_port_gets_the_end_and_no_reply() {
    local(async {
        let config = tls::server_config(&identity(&["gateway"])).unwrap();
        let server = Server::listen(ANY.into(), ServerSettings::GATEWAY, Some(config), |_, _| async { panic!() });
        let mut stream = TcpStream::connect(server.await.unwrap().address()).await.unwrap();
        stream.write_all(b"GET / HTTP/1.1\r\nHost: h\r\n\r\n").await.unwrap();
        assert!(!rest(Box::new(stream)).await.contains("HTTP"));
    });
}

/// 1.26.0 writes a reply in the step that makes it, so a cut directly behind it cannot take it back.
#[test]
fn the_end_of_all_connections_first_writes_the_replies_that_are_ready() {
    local(async {
        for is_secure in [false, true] {
            let config = is_secure.then(|| tls::server_config(&identity(&["gateway"])).unwrap());
            let responses = Rc::<RefCell<HashMap<String, Response>>>::default();
            let seen = responses.clone();
            let server = Server::listen(ANY.into(), ServerSettings::GATEWAY, config, move |request, response| {
                seen.borrow_mut().insert(request.target.clone(), response);
                async {}
            });
            let server = server.await.unwrap();
            let open = async |targets: &[&str]| -> Box<dyn Wire> {
                let stream = TcpStream::connect(server.address()).await.unwrap();
                let mut wire: Box<dyn Wire> = if is_secure {
                    let connector = TlsConnector::from(tls::pinned_client(None).unwrap());
                    Box::new(connector.connect(ServerName::try_from("asb").unwrap(), stream).await.unwrap())
                } else {
                    Box::new(stream)
                };
                let text: String =
                    targets.iter().map(|path| format!("GET {path} HTTP/1.1\r\nHost: h\r\n\r\n")).collect();
                wire.write_all(text.as_bytes()).await.unwrap();
                wire.flush().await.unwrap();
                wire
            };
            let ready = open(&["/ready"]).await;
            let last = open(&["/last"]).await;
            let two = open(&["/first", "/none"]).await;
            let behind = open(&["/slow", "/second"]).await;
            let after = open(&["/after"]).await;
            let parts_wire = open(&["/parts"]).await;
            let big = open(&["/big"]).await;
            for _ in 0..200 {
                if responses.borrow().len() == 9 {
                    break;
                }
                tokio::time::sleep(MS(10)).await;
            }
            let take = |path: &str| responses.borrow_mut().remove(path).unwrap_or_else(|| panic!("no {path}"));
            let (slow, none, late) = (take("/slow"), take("/none"), take("/after"));
            // No other task runs between these replies and the end.
            take("/ready").send(Reply::new(200).sized("ready"));
            take("/last").send(Reply::new(403).header("connection", "close").sized("last"));
            take("/first").send(Reply::new(200).sized("first"));
            take("/second").send(Reply::new(200).sized("second"));
            let size = 64 * 1024 * 1024;
            take("/big").send(Reply::new(200).sized(vec![b'x'; size]));
            let (parts, body) = stream();
            take("/parts").send(Reply::new(200).stream(body));
            assert!(parts.write("one"));
            server.close_all_connections();
            assert!(!parts.write("two"));
            for response in [slow, none, late] {
                response.send(Reply::new(200).sized("too late")).done().await;
            }
            // The client of `/big` reads nothing.
            timeout(MS(500), server.close()).await.expect("no wait for a client");
            for (wire, status, end) in [(ready, 200, "ready"), (last, 403, "last"), (two, 200, "first")] {
                let text = rest(wire).await;
                assert!(
                    text.starts_with(&format!("HTTP/1.1 {status} ")) && text.ends_with(end),
                    "{is_secure} {text:?}"
                );
                assert_eq!(text.matches("HTTP/1.1").count(), 1, "{is_secure} {text:?}");
            }
            assert_eq!((rest(behind).await, rest(after).await), (String::new(), String::new()), "{is_secure}");
            let text = rest(parts_wire).await;
            assert!(
                text.contains("one") && !text.contains("two") && !text.ends_with("0\r\n\r\n"),
                "{is_secure} {text:?}"
            );
            let text = rest(big).await;
            // Windows takes a write of any size at once.
            let is_cut = text.len() < size || cfg!(windows);
            assert!(text.starts_with("HTTP/1.1 200 ") && is_cut, "{is_secure} {}", text.len());
        }
    });
}

#[test]
fn the_end_of_all_connections_also_ends_a_handshake() {
    local(async {
        let config = tls::server_config(&identity(&["gateway"])).unwrap();
        let server = Server::listen(ANY.into(), ServerSettings::GATEWAY, Some(config), |_, _| async {});
        let server = server.await.unwrap();
        let mut stream = TcpStream::connect(server.address()).await.unwrap();
        // The start of a ClientHello
        stream.write_all(&[22, 3, 1, 1, 0, 1, 0]).await.unwrap();
        assert!(timeout(MS(100), stream.read(&mut [0])).await.is_err());
        server.close_all_connections();
        assert!(matches!(timeout(MS(5000), stream.read(&mut [0])).await, Ok(Ok(0) | Err(_))));
    });
}

#[test]
fn a_server_that_closes_ends_idle_connections_and_waits_for_the_others() {
    local(async {
        let server = Server::listen(ANY.into(), ServerSettings::LOOPBACK, None, |_, response| async {
            tokio::time::sleep(MS(200)).await;
            response.send(Reply::new(200).sized("late"));
        });
        let server = server.await.unwrap();
        let mut idle = TcpStream::connect(server.address()).await.unwrap();
        idle.write_all(b"GET / HTTP/1.1\r\nHost: h\r\n\r\n").await.unwrap();
        while !String::from_utf8_lossy(&read(&mut idle).await).ends_with("late") {}
        let busy = tokio::task::spawn_local({
            let target = ports(&server);
            async move { send(&target, get("/")).await.unwrap().bytes(10).await.unwrap() }
        });
        tokio::time::sleep(MS(50)).await;
        let started = Instant::now();
        let (end, ()) = tokio::join!(read(&mut idle), server.close());
        assert!(end.is_empty());
        assert!(started.elapsed() >= MS(100) && started.elapsed() < MS(1500), "{:?}", started.elapsed());
        assert_eq!(busy.await.unwrap(), b"late");
        assert_eq!(send(&ports(&server), get("/")).await.unwrap_err().code, "ECONNREFUSED");
        // The port is free again.
        Server::listen(server.address(), ServerSettings::LOOPBACK, None, |_, _| async {}).await.unwrap();
    });
}

async fn read(stream: &mut TcpStream) -> Vec<u8> {
    let mut buffer = vec![0; 4096];
    let count = stream.read(&mut buffer).await.unwrap();
    buffer.truncate(count);
    buffer
}

/// The relay of the baseline runs on Bun, which looks at `Content-Length` before the handler. These are its bytes with the same limit.
#[test]
fn a_server_with_a_limit_for_the_declared_body_refuses_a_longer_one_before_the_handler() {
    const REFUSAL: &str = "HTTP/1.1 413 Request Entity Too Large\r\nConnection: close\r\n\r\n";
    const EXPECT: &str = "Expect: 100-continue\r\n";
    const CONTINUE: &str = "HTTP/1.1 100 Continue\r\n\r\n";
    local(async {
        let settings = ServerSettings { max_declared_body: Some(10), ..ServerSettings::LOOPBACK };
        let server = Server::listen(ANY.into(), settings, None, |mut request, response| async move {
            response.send(Reply::new(200).sized(request.body.bytes(100).await.unwrap()));
        });
        let server = server.await.unwrap();
        let after_continue = format!("{CONTINUE}{REFUSAL}");
        for (method, size, line, wanted, ends) in [
            ("POST", 10, "", "HTTP/1.1 200 OK\r\n", false),
            ("POST", 11, "", REFUSAL, true),
            ("DELETE", 11, "", REFUSAL, true),
            ("GET", 11, "", "HTTP/1.1 200 OK\r\n", false),
            ("POST", 11, EXPECT, &after_continue, true),
        ] {
            let mut stream = TcpStream::connect(server.address()).await.unwrap();
            let head = format!("{method} / HTTP/1.1\r\nHost: h\r\nContent-Length: {size}\r\n{line}\r\n");
            stream.write_all((head + &"x".repeat(size)).as_bytes()).await.unwrap();
            let mut text = String::new();
            let mut buffer = [0; 1024];
            while let Ok(Ok(count @ 1..)) = tokio::time::timeout(MS(100), stream.read(&mut buffer)).await {
                text += &String::from_utf8_lossy(&buffer[..count]);
            }
            assert!(if ends { text == wanted } else { text.starts_with(wanted) }, "{method} {size}: {text}");
        }
    });
}

/// No baseline test: a new process has a copy of the closed listener until its `exec`.
/// On Windows, Rust gives no copy of a socket to a new process.
#[cfg(unix)]
#[test]
#[allow(unsafe_code)]
fn a_port_is_free_again_at_once_while_programs_start() {
    use std::os::unix::process::CommandExt;
    let starts = thread::spawn(|| {
        for _ in 0..40 {
            let mut command = std::process::Command::new("true");
            // A slow `exec`. `usleep` only makes a system call.
            unsafe {
                command.pre_exec(|| {
                    libc::usleep(3000);
                    Ok(())
                });
            }
            asb_core::process::start(&mut command).unwrap().wait().unwrap();
            // The lock is not fair: the test gets its turn here.
            thread::sleep(MS(1));
        }
    });
    local(async {
        let listen = async |address| Server::listen(address, ServerSettings::GATEWAY, None, |_, _| async {}).await;
        let mut server = listen(ANY.into()).await.unwrap();
        while !starts.is_finished() {
            let address = server.address();
            server.close().await;
            server = listen(address).await.unwrap();
        }
    });
    starts.join().unwrap();
}
