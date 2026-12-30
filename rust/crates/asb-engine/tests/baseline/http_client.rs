//! The HTTP client: the order of the addresses, the requests to the members, and the rest.

use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use asb_core::js::{self, Lossless};
use asb_core::platform::Env;
use asb_engine::http::{
    Address, Call, ClientError, ClientReply, KeptConnections, Limits, MemberCall, Reply, Request, Response, Server,
    ServerSettings, Target, address_order, fetch, request_member, send, stream, tls,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::AbortHandle;
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::version::TLS12;
use tokio_rustls::rustls::{ClientConfig, ServerConfig};

use crate::http::{identity, local};

const MS: fn(u64) -> Duration = Duration::from_millis;

/// A TCP listener in front of a server. It counts the connections, also those with no request.
struct Front {
    port: u16,
    accepted: Rc<Cell<usize>>,
    open: Rc<RefCell<Vec<AbortHandle>>>,
    /// Where the next connection goes; `None` takes it and says nothing.
    next: Rc<Cell<Option<SocketAddr>>>,
}

impl Front {
    async fn listen(address: SocketAddr, server: Option<SocketAddr>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(address).await?;
        let port = listener.local_addr()?.port();
        let (accepted, open, next) =
            (Rc::<Cell<usize>>::default(), Rc::<RefCell<Vec<AbortHandle>>>::default(), Rc::new(Cell::new(server)));
        let front = Self { port, accepted: accepted.clone(), open: open.clone(), next: next.clone() };
        tokio::task::spawn_local(async move {
            loop {
                let (mut client, _) = listener.accept().await.unwrap();
                accepted.set(accepted.get() + 1);
                let server = next.get();
                let task = tokio::task::spawn_local(async move {
                    let Some(server) = server else { return std::future::pending().await };
                    let mut server = TcpStream::connect(server).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                });
                open.borrow_mut().push(task.abort_handle());
            }
        });
        Ok(front)
    }

    fn open(&self) -> usize {
        self.open.borrow_mut().retain(|task| !task.is_finished());
        self.open.borrow().len()
    }

    async fn until_open(&self, count: usize) {
        for _ in 0..200 {
            if self.open() == count {
                return;
            }
            tokio::time::sleep(MS(10)).await;
        }
        assert_eq!(self.open(), count);
    }
}

struct Record {
    method: String,
    target: String,
    headers: Vec<Option<String>>,
    client: String,
}

/// `tlsServer`: a server with one certificate, its requests, and its connections.
struct Member {
    records: Rc<RefCell<Vec<Record>>>,
    front: Front,
    server: Server,
    pin: String,
}

async fn member<R: Future<Output = ()> + 'static>(
    name: &str,
    handler: impl Fn(Request, Response) -> R + 'static,
) -> Member {
    member_with(name, tls::server_config(&identity(&[name])).unwrap(), handler).await
}

async fn member_with<R: Future<Output = ()> + 'static>(
    name: &str,
    config: Arc<ServerConfig>,
    handler: impl Fn(Request, Response) -> R + 'static,
) -> Member {
    let records = Rc::<RefCell<Vec<Record>>>::default();
    let seen = records.clone();
    let listener = Server::listen(any_port(), ServerSettings::GATEWAY, Some(config), move |request, response| {
        seen.borrow_mut().push(Record {
            method: request.method.clone(),
            target: request.target.clone(),
            headers: ["if-none-match", "accept-encoding", "content-type"].map(|name| request.header(name)).into(),
            client: request.peer.certificate.as_deref().map(tls::fingerprint).unwrap_or_default(),
        });
        handler(request, response)
    });
    let server = listener.await.unwrap();
    let front = Front::listen(any_port(), Some(server.address())).await.unwrap();
    Member { records, front, server, pin: pin_of(name) }
}

fn any_port() -> SocketAddr {
    ([127, 0, 0, 1], 0).into()
}

fn pin_of(name: &str) -> String {
    tls::fingerprint(&identity(&[name]).chain[0])
}

fn client() -> Arc<ClientConfig> {
    tls::pinned_client(Some(&identity(&["member"]))).unwrap()
}

fn addresses(list: &[(&str, &str)]) -> Vec<Address> {
    list.iter().map(|(kind, address)| Address { kind: (*kind).into(), address: (*address).into() }).collect()
}

/// The options of `peerRequest`, with the values that most tests use.
#[derive(Clone)]
struct Options {
    addresses: Vec<Address>,
    port: u32,
    pin: String,
    etag: &'static str,
    timeout: Duration,
    max_bytes: usize,
}

impl Member {
    fn options(&self) -> Options {
        Options {
            addresses: addresses(&[("lan", "127.0.0.1")]),
            port: self.front.port.into(),
            pin: self.pin.clone(),
            etag: "",
            timeout: MS(4000),
            max_bytes: 4 * 1024 * 1024,
        }
    }

    fn counts(&self) -> (usize, usize) {
        (self.records.borrow().len(), self.front.accepted.get())
    }
}

async fn request(
    kept: &KeptConnections,
    path: &str,
    body: Option<Value>,
    options: &Options,
) -> Result<ClientReply, ClientError> {
    let call = MemberCall {
        addresses: &options.addresses,
        port: options.port,
        fingerprint: &options.pin,
        config: client(),
        method: if body.is_some() { "POST" } else { "GET" },
        path,
        body: body.map(|body| (body.to_string().into(), "application/json")),
        headers: Vec::new(),
        etag: options.etag,
        timeout: options.timeout,
        last_address: "",
        max_bytes: options.max_bytes,
    };
    request_member(kept, &call).await
}

fn ok(response: Response) {
    response.send(Reply::new(200).sized(r#"{"ok":true}"#));
}

fn gzip(text: &str) -> Vec<u8> {
    let mut reader = flate2::read::GzEncoder::new(text.as_bytes(), flate2::Compression::default());
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut bytes).unwrap();
    bytes
}

#[test]
fn addresses_go_in_the_order_last_good_lan_zerotier_tailscale() {
    let list = addresses(&[("tailscale", "100.64.0.1"), ("zerotier", "10.1.0.1"), ("lan", "192.168.1.2")]);
    let kinds = |last| address_order(&list, last).iter().map(|item| item.kind.clone()).collect::<Vec<_>>();
    assert_eq!(kinds(""), ["lan", "zerotier", "tailscale"]);
    assert_eq!(kinds("100.64.0.1"), ["tailscale", "lan", "zerotier"]);
}

#[test]
fn the_peer_client_pins_the_server_certificate_sends_its_own_and_limits_replies() {
    local(async {
        let server = member("gateway", |request, response| async move {
            let zipped = |text: &str| Reply::new(200).header("content-encoding", "gzip").sized(gzip(text));
            let long = |size: usize| format!("\"{}\"", "x".repeat(size));
            let reply = match &*request.target {
                "/gzip" => zipped(r#"{"zipped":true}"#),
                "/bomb" => zipped(&long(4 * 1024 * 1024)),
                "/large" => Reply::new(200).sized(long(4 * 1024 * 1024)),
                "/peer/v1/activity?period=7d" => zipped(&long(5 * 1024 * 1024)),
                "/slow" => std::future::pending().await,
                "/text" => Reply::new(200).sized("text"),
                "/half" => Reply::new(200).sized(r#"["a\ud83d","a\ud83e"]"#),
                "/none" => Reply::new(304).header("etag", "\"e1\""),
                path => Reply::new(200).header("etag", "\"e1\"").sized(json!({ "path": path }).to_string()),
            };
            response.send(reply);
        })
        .await;
        let kept = KeptConnections::default();
        // Only `/slow` tests a time limit.
        let options = Options { timeout: MS(30_000), ..server.options() };
        let reply =
            request(&kept, "/peer/v1/hello", None, &Options { etag: "\"e0\"", ..options.clone() }).await.unwrap();
        assert_eq!((reply.status, &*reply.etag, &*reply.address), (200, "\"e1\"", "127.0.0.1"));
        assert_eq!(reply.body.to_value(), json!({ "path": "/peer/v1/hello" }));
        {
            let records = server.records.borrow();
            assert_eq!(records[0].client, pin_of("member"));
            assert_eq!(records[0].headers, [Some("\"e0\"".into()), Some("gzip".into()), None]);
            assert_eq!((&*records[0].method, &*records[0].target), ("GET", "/peer/v1/hello"));
        }
        // A wrong pin stops before the request goes out.
        let wrong = Options { pin: pin_of("self"), ..options.clone() };
        let error = request(&kept, "/peer/v1/join", Some(json!({ "code": "secret" })), &wrong).await.unwrap_err();
        assert_eq!((&*error.code, error.handed_off), ("pin-mismatch", false));
        assert_eq!(server.records.borrow().len(), 1);
        // Addresses that do not answer are skipped in order; the working address comes back for the next request.
        let two = addresses(&[("tailscale", "127.0.0.1"), ("lan", "127.0.0.9")]);
        let tried = request(&kept, "/x", None, &Options { addresses: two, timeout: MS(1000), ..options.clone() })
            .await
            .unwrap();
        assert_eq!(tried.address, "127.0.0.1");
        assert_eq!(request(&kept, "/post", Some(json!({ "left": 1 })), &options).await.unwrap().status, 200);
        assert_eq!(server.records.borrow().last().unwrap().headers[2].as_deref(), Some("application/json"));
        assert_eq!(request(&kept, "/gzip", None, &options).await.unwrap().body.to_value(), json!({ "zipped": true }));
        assert_eq!(request(&kept, "/bomb", None, &options).await.unwrap_err().code, "too-large");
        assert_eq!(request(&kept, "/large", None, &options).await.unwrap_err().code, "too-large");
        // The activity request takes more: a reply of 5 MiB after gunzip passes there and is too large for the default.
        let activity = "/peer/v1/activity?period=7d";
        let large = Options { max_bytes: 16 * 1024 * 1024, ..options.clone() };
        let body = request(&kept, activity, None, &large).await.unwrap().body;
        assert_eq!(body.to_value().as_str().unwrap().len(), 5 * 1024 * 1024);
        assert_eq!(request(&kept, activity, None, &options).await.unwrap_err().code, "too-large");
        let slow = request(&kept, "/slow", None, &Options { timeout: MS(200), ..options.clone() }).await.unwrap_err();
        assert_eq!((&*slow.code, slow.handed_off), ("timeout", true));
        // Two labels with half an emoji, a body that is no JSON, no body, and no address.
        let half = request(&kept, "/half", None, &options).await.unwrap().body;
        assert_eq!(js::stringify_lossless(&half), r#"["a\ud83d","a\ud83e"]"#);
        assert_eq!(request(&kept, "/text", None, &options).await.unwrap_err().message, "invalid-json");
        let none = request(&kept, "/none", None, &options).await.unwrap();
        assert_eq!((none.status, none.body, &*none.etag), (304, Lossless::Null, "\"e1\""));
        let nowhere = request(&kept, "/", None, &Options { addresses: Vec::new(), ..options }).await.unwrap_err();
        assert_eq!((&*nowhere.code, &*nowhere.message), ("", "no-address"));
    });
}

const GET_TIMEOUT: Duration = Duration::from_millis(if cfg!(target_os = "linux") { 250 } else { 1000 });

#[test]
fn a_post_goes_to_the_next_address_only_when_it_did_not_go_out_and_a_get_tries_each_address() {
    local(async {
        let answers = Rc::new(Cell::new(false));
        let answer = answers.clone();
        let server = member("gateway", move |_, response| {
            let answers = answer.get();
            async move { if answers { ok(response) } else { std::future::pending().await } }
        })
        .await;
        let kept = KeptConnections::default();
        let twice =
            Options { addresses: addresses(&[("lan", "127.0.0.1"), ("zerotier", "127.0.0.1")]), ..server.options() };
        let deliver = |options: Options| {
            let kept = kept.clone();
            async move { request(&kept, "/peer/v1/deliver", Some(json!({ "n": 1 })), &options).await }
        };
        // The first address takes the POST and does not answer: the second address does not get it.
        let error = deliver(Options { timeout: 2 * GET_TIMEOUT, ..twice.clone() }).await.unwrap_err();
        assert_eq!((&*error.code, error.handed_off, server.records.borrow().len()), ("timeout", true, 1));
        // A GET tries the next address after any failure.
        let error = request(&kept, "/peer/v1/peers", None, &Options { timeout: GET_TIMEOUT, ..twice.clone() })
            .await
            .unwrap_err();
        assert_eq!((&*error.code, server.records.borrow().len()), ("timeout", 3));
        // A refused connection: the POST goes to the next address.
        answers.set(true);
        let refused = addresses(&[("lan", "127.0.0.9"), ("zerotier", "127.0.0.1")]);
        let second = deliver(Options { addresses: refused, timeout: MS(6000), ..twice.clone() }).await.unwrap();
        assert_eq!((second.status, &*second.address, server.records.borrow().len()), (200, "127.0.0.1", 4));
        // A wrong certificate at the first address: the request does not go out there, and the second address gets it.
        let other = member("self", |_, response| async { ok(response) }).await;
        let port = other.front.port.into();
        let next = other.front.next.clone();
        let (accepted, good) = (other.front.accepted.clone(), server.server.address());
        tokio::task::spawn_local(async move {
            while accepted.get() == 0 {
                tokio::task::yield_now().await;
            }
            next.set(Some(good));
        });
        let third = deliver(Options { port, timeout: MS(6000), ..twice }).await.unwrap();
        assert_eq!((third.status, server.records.borrow().len(), other.counts()), (200, 5, (0, 2)));
    });
}

#[test]
fn a_post_address_that_hangs_before_the_handoff_gets_only_its_share_of_the_time() {
    local(async {
        let server = member("gateway", |_, response| async { ok(response) }).await;
        // A TCP listener that never starts TLS, on another loopback address with the same port.
        let Ok(_silent) = Front::listen(([127, 0, 0, 2], server.front.port).into(), None).await else {
            return eprintln!("127.0.0.2 cannot be bound here.");
        };
        let kept = KeptConnections::default();
        let options =
            Options { addresses: addresses(&[("lan", "127.0.0.2"), ("zerotier", "127.0.0.1")]), ..server.options() };
        // Its half is also enough for a TLS start on a busy PC.
        let timeout = 24 * GET_TIMEOUT;
        let started = Instant::now();
        let reply =
            request(&kept, "/peer/v1/deliver", Some(json!({ "n": 1 })), &Options { timeout, ..options.clone() })
                .await
                .unwrap();
        assert_eq!((reply.status, &*reply.address, server.records.borrow().len()), (200, "127.0.0.1", 1));
        assert!(started.elapsed() < timeout);
        // A GET keeps its full timeout at each address, also before the handoff.
        let started = Instant::now();
        let listed =
            request(&kept, "/peer/v1/peers", None, &Options { timeout: GET_TIMEOUT, ..options }).await.unwrap();
        assert_eq!(listed.address, "127.0.0.1");
        assert!(started.elapsed() >= GET_TIMEOUT.mul_f64(0.95));
    });
}

#[test]
fn get_requests_keep_one_tls_connection_for_each_address_and_post_requests_always_use_a_new_one() {
    local(async {
        let delay = Rc::new(Cell::new(0));
        let wait = delay.clone();
        let server = member("gateway", move |_, response| {
            let wait = MS(wait.get());
            async move {
                tokio::time::sleep(wait).await;
                ok(response);
            }
        })
        .await;
        let (kept, options) = (KeptConnections::default(), server.options());
        for path in ["/peer/v1/sessions?n=0", "/peer/v1/sessions?n=1"] {
            request(&kept, path, None, &options).await.unwrap();
        }
        // One handshake for two GETs, and each one carries the client certificate.
        assert_eq!(server.counts(), (2, 1));
        assert!(server.records.borrow().iter().all(|record| record.client == pin_of("member")));
        // A POST never takes the kept socket and never leaves one: a closed socket could fail after the hand-off.
        assert_eq!(request(&kept, "/peer/v1/deliver", Some(json!({ "n": 1 })), &options).await.unwrap().status, 200);
        assert_eq!(server.counts(), (3, 2));
        server.front.until_open(1).await;
        // Four GETs at the same time use four sockets; after they end, at most 2 sockets stay open.
        delay.set(50);
        let get = || request(&kept, "/peer/v1/peers", None, &options);
        let (a, b, c, d) = tokio::join!(get(), get(), get(), get());
        assert!([a, b, c, d].iter().all(Result::is_ok));
        assert_eq!(server.counts(), (7, 5));
        server.front.until_open(2).await;
        tokio::time::sleep(MS(50)).await;
        assert_eq!(server.front.open(), 2);
    });
}

#[test]
fn a_kept_connection_serves_only_the_pin_that_it_passed_with() {
    local(async {
        let server = member("gateway", |_, response| async { ok(response) }).await;
        let (kept, options) = (KeptConnections::default(), server.options());
        request(&kept, "/peer/v1/hello", None, &options).await.unwrap();
        assert_eq!((server.counts(), server.front.open()), ((1, 1), 1));
        // Another pin for the same address and port never uses or closes the kept socket. Its new connection fails at the pin.
        let other = Options { pin: pin_of("self"), ..options.clone() };
        assert_eq!(request(&kept, "/peer/v1/hello", None, &other).await.unwrap_err().code, "pin-mismatch");
        assert_eq!(server.counts(), (1, 2));
        server.front.until_open(1).await;
        // The kept socket of the first pin stays open: the next GET with that pin uses it again.
        request(&kept, "/peer/v1/hello", None, &options).await.unwrap();
        assert_eq!((server.counts(), server.front.open()), ((2, 2), 1));
    });
}

/// Members on two LANs can have the same private address and port: B is at 127.0.0.1, and C lists that address first, then its own.
#[test]
fn a_get_that_fails_at_the_pin_on_the_address_and_port_of_another_member_does_not_close_the_kept_socket_of_that_member()
{
    local(async {
        let b = member("gateway", |_, response| async { ok(response) }).await;
        let c = member("self", |_, response| async { ok(response) }).await;
        let Ok(_front) = Front::listen(([127, 0, 0, 2], b.front.port).into(), Some(c.server.address())).await else {
            return eprintln!("127.0.0.2 cannot be bound here.");
        };
        let kept = KeptConnections::default();
        request(&kept, "/peer/v1/sessions", None, &b.options()).await.unwrap();
        assert_eq!(b.counts(), (1, 1));
        // The GET to C tries the address of B first: the pin stops it there before any request byte, and C answers.
        let two = addresses(&[("lan", "127.0.0.1"), ("zerotier", "127.0.0.2")]);
        let options = Options { addresses: two, pin: c.pin.clone(), ..b.options() };
        let reply = request(&kept, "/peer/v1/sessions", None, &options).await.unwrap();
        assert_eq!((&*reply.address, b.counts(), c.records.borrow().len()), ("127.0.0.2", (1, 2), 1));
        // The kept socket of B stays open: the next GET to B uses it again.
        request(&kept, "/peer/v1/sessions", None, &b.options()).await.unwrap();
        assert_eq!((b.counts(), b.front.open()), ((2, 2), 1));
    });
}

#[test]
fn a_server_that_changes_its_certificate_is_stopped_at_the_pin_on_a_new_connection_before_any_request_byte() {
    local(async {
        let server = member("gateway", |_, response| async { ok(response) }).await;
        let other = member("self", |_, response| async { ok(response) }).await;
        let (kept, options) = (KeptConnections::default(), server.options());
        request(&kept, "/peer/v1/hello", None, &options).await.unwrap();
        // A connection keeps the certificate of its own handshake, so the kept socket still serves.
        server.front.next.set(Some(other.server.address()));
        request(&kept, "/peer/v1/hello", None, &options).await.unwrap();
        assert_eq!(server.counts(), (2, 1));
        // The server closes the kept socket. The next GET meets the new certificate on a new connection.
        for task in server.front.open.borrow().iter() {
            task.abort();
        }
        for _ in 0..2 {
            assert_eq!(request(&kept, "/peer/v1/hello", None, &options).await.unwrap_err().code, "pin-mismatch");
        }
        assert_eq!((server.counts().0, other.counts().0), (2, 0));
    });
}

#[derive(Clone, Copy, PartialEq)]
enum Behavior {
    Answer,
    DropFirst,
    Drop,
    DropThenHang,
    Hang,
}

/// A server that ends some requests with no reply.
async fn dropping() -> (Member, Rc<Cell<Behavior>>) {
    let behavior = Rc::new(Cell::new(Behavior::Answer));
    let next = behavior.clone();
    let server = member("gateway", move |_, response| {
        let now = next.get();
        match now {
            Behavior::DropFirst => next.set(Behavior::Answer),
            Behavior::DropThenHang => next.set(Behavior::Hang),
            _ => {}
        }
        async move {
            match now {
                Behavior::Answer => ok(response),
                Behavior::Hang => std::future::pending().await,
                _ => response.destroy(),
            }
        }
    });
    (server.await, behavior)
}

#[test]
fn a_get_that_fails_on_a_kept_socket_before_any_reply_byte_goes_again_one_time_on_a_new_connection() {
    local(async {
        let (server, behavior) = dropping().await;
        let (kept, options) = (KeptConnections::default(), server.options());
        let get = || request(&kept, "/peer/v1/sessions", None, &options);
        get().await.unwrap();
        // The member closes the kept socket as the request arrives: the retry on a new connection answers.
        behavior.set(Behavior::DropFirst);
        assert_eq!((get().await.unwrap().body.to_value(), server.counts()), (json!({ "ok": true }), (3, 2)));
        // The retry connection is not kept: the next GET opens a kept one. Now every request is dropped.
        get().await.unwrap();
        assert_eq!(server.counts(), (4, 3));
        behavior.set(Behavior::Drop);
        assert_eq!(get().await.unwrap_err().code, "ECONNRESET");
        assert_eq!(server.counts().0, 6, "a kept socket gives the first try, a new connection the one retry");
        // With no kept socket the first try is on a new connection, so there is no retry.
        assert_eq!(get().await.unwrap_err().code, "ECONNRESET");
        assert_eq!(server.counts().0, 7);
        // A POST is never repeated; the error says that the request went out.
        let error = request(&kept, "/peer/v1/deliver", Some(json!({ "n": 1 })), &options).await.unwrap_err();
        assert_eq!((&*error.code, error.handed_off, server.counts().0), ("ECONNRESET", true, 8));
    });
}

#[test]
fn the_retry_of_a_get_uses_the_rest_of_the_same_timeout() {
    local(async {
        let (server, behavior) = dropping().await;
        let kept = KeptConnections::default();
        request(&kept, "/peer/v1/sessions", None, &server.options()).await.unwrap();
        behavior.set(Behavior::DropThenHang);
        let started = Instant::now();
        let error = request(&kept, "/peer/v1/sessions", None, &Options { timeout: MS(600), ..server.options() })
            .await
            .unwrap_err();
        assert_eq!(error.code, "timeout");
        let took = started.elapsed();
        assert!(took >= MS(550) && took < MS(1100), "the GET and its retry took {took:?}");
    });
}

#[test]
fn the_peer_client_refuses_a_server_below_tls_1_3_also_with_the_kept_connection() {
    local(async {
        #[allow(deprecated)]
        let old = ServerConfig::builder_with_provider(ring::default_provider().into())
            .with_protocol_versions(&[&TLS12])
            .unwrap();
        let own = identity(&["gateway"]);
        let old = old.with_no_client_auth().with_single_cert(own.chain, own.key).unwrap();
        let server = member_with("gateway", old.into(), |_, response| async { ok(response) }).await;
        for body in [None, Some(json!({}))] {
            let error =
                request(&KeptConnections::default(), "/peer/v1/hello", body, &server.options()).await.unwrap_err();
            assert_eq!((&*error.code, &*error.message), ("EPROTO", "tlsv1 alert protocol version"));
        }
        assert_eq!(server.records.borrow().len(), 0);
    });
}

#[test]
fn close_peer_agents_closes_the_kept_connections_of_that_member_only() {
    local(async {
        let (server, behavior) = dropping().await;
        let (kept, options) = (KeptConnections::default(), server.options());
        request(&kept, "/peer/v1/hello", None, &options).await.unwrap();
        kept.close(&"f".repeat(64));
        tokio::time::sleep(MS(50)).await;
        assert_eq!(server.front.open(), 1);
        kept.close(&server.pin);
        server.front.until_open(0).await;
        // It also ends a request that waits. That is a failure of a used connection, so the request goes again on a new one, one time.
        request(&kept, "/peer/v1/hello", None, &options).await.unwrap();
        behavior.set(Behavior::Hang);
        let (error, ()) = tokio::join!(request(&kept, "/peer/v1/sessions", None, &options), async {
            tokio::time::sleep(MS(50)).await;
            kept.close(&server.pin);
        });
        assert!(error.is_err());
        server.front.until_open(0).await;
    });
}

/// A run of the baseline gives the same: the member answers the ClientHello after 300 ms, and `closePeerAgents` comes at 50 ms.
#[test]
fn close_peer_agents_ends_a_get_inside_its_handshake_at_once() {
    local(async {
        let (server, _) = dropping().await;
        let listener = TcpListener::bind(any_port()).await.unwrap();
        let port = listener.local_addr().unwrap().port().into();
        let address = server.server.address();
        let member = tokio::task::spawn_local(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            tokio::time::sleep(MS(300)).await;
            let mut server = TcpStream::connect(address).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
        });
        let (kept, options) = (KeptConnections::default(), Options { port, ..server.options() });
        let started = Instant::now();
        let (reply, ()) = tokio::join!(request(&kept, "/peer/v1/sessions", None, &options), async {
            tokio::time::sleep(MS(50)).await;
            kept.close(&server.pin);
        });
        let error = reply.unwrap_err();
        assert_eq!((&*error.code, &*error.message, error.handed_off), ("ECONNRESET", "socket hang up", false));
        assert!(started.elapsed() < MS(250), "{:?}", started.elapsed());
        member.await.unwrap();
        assert_eq!(server.records.borrow().len(), 0);
    });
}

#[test]
fn a_bad_member_port_rejects_at_once_and_leaves_no_timer_that_throws_later() {
    local(async {
        let (server, _) = dropping().await;
        let options = Options { port: 70000, timeout: MS(20), ..server.options() };
        let error = request(&KeptConnections::default(), "/peer/v1/hello", None, &options).await.unwrap_err();
        assert_eq!(error.code, "ERR_SOCKET_BAD_PORT");
    });
}

fn get(path: &str, limits: Limits) -> Call {
    Call { method: "GET", path: path.into(), headers: Vec::new(), body: None, limits }
}

#[test]
fn a_request_has_a_limit_for_all_of_it_and_a_limit_for_the_time_with_no_byte() {
    local(async {
        let server = Server::listen(any_port(), ServerSettings::LOOPBACK, None, |request, response| async move {
            let (parts, body) = stream();
            response.send(Reply::new(200).stream(body));
            let count = if request.target == "/hang" { 1 } else { 8 };
            for _ in 0..count {
                parts.write("part");
                tokio::time::sleep(MS(50)).await;
            }
            if request.target == "/hang" {
                std::future::pending::<()>().await;
            }
            parts.end();
        });
        let server = server.await.unwrap();
        let target = Target::loopback(server.address().port());
        let all = async |path: &str, limits| -> Result<Vec<u8>, ClientError> {
            send(&target, get(path, limits)).await?.bytes(1000).await
        };
        let idle = Limits { idle: Some(MS(150)), ..Limits::default() };
        // 400 ms, and never 150 ms with no byte.
        assert_eq!(all("/", idle).await.unwrap(), b"part".repeat(8));
        let total = Limits { total: Some(MS(150)), ..Limits::default() };
        for (path, limits) in [("/hang", idle), ("/", total)] {
            let started = Instant::now();
            let error = all(path, limits).await.unwrap_err();
            assert_eq!((&*error.code, error.handed_off), ("timeout", true));
            assert!((MS(140)..MS(350)).contains(&started.elapsed()), "{:?}", started.elapsed());
        }
        // A server that changes to another protocol: Node.js closes the connection, and the request has no other event.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let changing = Target::loopback(listener.local_addr().unwrap().port());
        tokio::task::spawn_local(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.write_all(b"HTTP/1.1 101 x\r\nConnection: upgrade\r\nUpgrade: x\r\n\r\n").await.unwrap();
            while let Ok(1..) = stream.read(&mut [0; 1024]).await {}
        });
        assert_eq!(send(&changing, get("/", total)).await.unwrap_err().code, "timeout");
        let mut reply = send(&target, get("/", idle)).await.unwrap();
        assert_eq!(reply.bytes(31).await.unwrap_err().code, "too-large");
        let mut reply = send(&target, get("/", idle)).await.unwrap();
        assert_eq!(reply.first_bytes(10).await.unwrap(), b"partpart");
        let bad = Call { headers: vec![("x-a", "a\nb".into())], ..get("/", idle) };
        let error = send(&target, bad).await.unwrap_err();
        assert_eq!(
            (&*error.code, &*error.message),
            ("ERR_INVALID_CHAR", "Invalid character in header content [\"x-a\"]")
        );
        // A host of a settings file that a person changed.
        let bad = Target { host: "a\nb".into(), ..target.clone() };
        let message = send(&bad, get("/", idle)).await.unwrap_err().message;
        assert_eq!(message, "Invalid character in header content [\"Host\"]");
        assert_eq!(send(&target, get("/a b", idle)).await.unwrap_err().code, "ERR_UNESCAPED_CHARACTERS");
    });
}

#[test]
fn fetch_follows_redirects_unpacks_gzip_and_has_a_size_limit() {
    local(async {
        let server = Server::listen(any_port(), ServerSettings::LOOPBACK, None, |request, response| async move {
            let accept = request.header("accept").unwrap_or_default();
            response.send(match &*request.target {
                "/a/one" => Reply::new(302).header("location", "../two?x=1"),
                "/two?x=1" => Reply::new(200).header("content-encoding", "gzip").sized(gzip(&accept)),
                "/ring" => Reply::new(301).header("location", "/ring"),
                "/here" => Reply::new(302).header("location", "/names"),
                "/there" => Reply::new(302).header("location", &request.header("x-other").unwrap()),
                "/names" => {
                    let names = ["authorization", "proxy-authorization", "cookie", "x-other"];
                    Reply::new(200)
                        .sized(names.map(|name| request.header(name).map_or('-', |_| '+')).iter().collect::<String>())
                }
                "/packed" => Reply::new(200).header("content-encoding", "gzip").sized(gzip(&"x".repeat(1000))),
                "/chunked" => {
                    let (parts, body) = stream();
                    parts.write("x".repeat(1000));
                    parts.end();
                    Reply::new(200).stream(body)
                }
                _ => Reply::new(404).sized("x".repeat(1000)),
            });
        });
        let server = server.await.unwrap();
        let web = tls::web_client(&Env::new()).unwrap();
        let base = format!("http://{}", server.address());
        let get = async |path: &str, limit| {
            fetch(&format!("{base}{path}"), &[("accept", "application/json".into())], &web, MS(2000), limit).await
        };
        assert_eq!(get("/a/one", 1000).await.unwrap(), (200, b"application/json".to_vec()));
        assert_eq!(get("/other", 1000).await.unwrap(), (404, b"x".repeat(1000)));
        for path in ["/other", "/packed", "/chunked"] {
            assert_eq!(get(path, 999).await.unwrap_err().code, "too-large", "{path}");
            assert!(get(path, 1000).await.is_ok(), "{path}");
        }
        assert_eq!(get("/ring", 1000).await.unwrap_err().message, "fetch failed");
        // A key goes only to its own server.
        let other = format!("http://localhost:{}/names", server.address().port());
        let mut keys = ["authorization", "proxy-authorization", "cookie"].map(|name| (name, "key".to_owned())).to_vec();
        keys.push(("x-other", other));
        for (path, names) in [("/here", "++++"), ("/there", "---+")] {
            let (_, body) = fetch(&format!("{base}{path}"), &keys, &web, MS(2000), 1000).await.unwrap();
            assert_eq!(String::from_utf8(body).unwrap(), names, "{path}");
        }
        assert!(fetch("ftp://h/", &[], &web, MS(100), 10).await.is_err());
    });
}

/// Windows itself would try for 2 s, and libuv turns this off for a loopback address.
#[test]
fn a_closed_port_of_this_pc_refuses_at_once() {
    local(async {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let start = Instant::now();
        let call = Call { method: "GET", path: "/".into(), headers: Vec::new(), body: None, limits: Limits::default() };
        assert_eq!(send(&Target::loopback(port), call).await.err().unwrap().code, "ECONNREFUSED");
        assert!(start.elapsed() < Duration::from_millis(1500), "{:?}", start.elapsed());
    });
}
