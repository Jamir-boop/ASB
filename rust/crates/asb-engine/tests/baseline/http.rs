//! The results, the error texts, and the certificate checks of the HTTP client against `fixtures/http.json`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use asb_core::js;
use asb_core::platform::Env;
use asb_engine::http::{
    Call, ClientError, Limits, Reply, Request, RequestUrl, Response, Security, Server, ServerSettings, Target, gunzip,
    send, tls,
};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::LocalSet;

pub static VALUES: LazyLock<Value> = LazyLock::new(|| js::parse(include_str!("../fixtures/http.json")).unwrap());

/// A port for a server that starts later or starts again. It is below the ports that the system gives to other sockets (32768 and more on Linux,
/// 49152 on Windows), so no other connection takes it before that.
pub async fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        // Test programs that run at the same time start at different places.
        let number = std::process::id().wrapping_mul(1009).wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed));
        let port = 10_000 + (number % 22_000) as u16;
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            end_listener(listener);
            return port;
        }
    }
}

/// Frees the port also when a program that another test starts has a copy of the socket.
pub fn end_listener(listener: TcpListener) {
    #[cfg(unix)]
    rustix::net::shutdown(&listener, rustix::net::Shutdown::Both).unwrap();
    #[cfg(not(unix))]
    drop(listener);
}

pub fn local<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    LocalSet::new().block_on(&runtime, work)
}

fn rows(table: &str) -> &'static [Value] {
    let rows = VALUES[table].as_array().unwrap();
    assert!(rows.len() > 1, "{table}");
    rows
}

pub fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// Fails with every row whose result differs.
pub fn compare(results: impl IntoIterator<Item = (String, Value, Value)>) {
    let failures: Vec<String> = results
        .into_iter()
        .filter(|(_, got, wanted)| got != wanted)
        .map(|(name, got, wanted)| format!("{name}\n  got    {got}\n  wanted {wanted}"))
        .collect();
    assert!(failures.is_empty(), "{} differ\n{}", failures.len(), failures[..failures.len().min(25)].join("\n"));
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

#[cfg(unix)]
fn bytes_of(text: &str) -> Vec<u8> {
    text.chars().map(|letter| u8::try_from(letter).unwrap()).collect()
}

/// The phone gateway compares this path with its allowlist and forwards it. The next server reads it again and must find the same one.
#[test]
fn a_target_has_one_path_that_stays_the_same_when_it_is_read_again() {
    for (target, path) in [
        ("/", Some("/")),
        ("/a//b/", Some("/a//b/")),
        ("/a#b?c", Some("/a")),
        ("/a/../api/panel", Some("/api/panel")),
        ("/../../api", Some("/api")),
        ("/a/%2e%2e/b", Some("/b")),
        ("/a/.%2E/%2e/b", Some("/b")),
        ("/a/..%2f..%2fb", Some("/a/..%2f..%2fb")),
        ("/a/%252e%252e/b", Some("/a/%252e%252e/b")),
        ("/api\\panel", Some("/api/panel")),
        ("\\a\\..\\api", Some("/api")),
        ("//other/api/panel", Some("/api/panel")),
        ("\\\\other\\api", Some("/api")),
        ("http://other/a/../api", Some("/api")),
        ("https://user:key@other:1/api?x=1", Some("/api")),
        ("*", Some("/*")),
        ("/a\tb", Some("/ab")),
        ("//", None),
        ("//other:99999/x", None),
        ("http://[", None),
        ("asb:/a/..\\..\\api", None),
        ("file:///api", None),
        ("mailto:x", None),
    ] {
        let read = |target: &str| RequestUrl::parse(target, "https://asb").map(|url| url.path);
        assert_eq!(read(target).as_deref(), path, "{target}");
        if let Some(path) = path {
            assert_eq!(read(path).as_deref(), Some(path), "{target}");
        }
    }
    let url = RequestUrl::parse("/a?x=1&y=%20+&x=3&z", "https://asb").unwrap();
    assert_eq!((url.get("x"), url.get("y"), url.get("z"), url.get("w")), (Some("1"), Some("  "), Some(""), None));
    assert_eq!(url.get_all("x").collect::<Vec<_>>(), ["1", "3"]);
}

/// The servers read a target before they check the key of the client, so no target can take long. The longest one has 16 KiB.
#[test]
fn a_long_target_takes_no_long_time() {
    let same = |target: String| (target.clone(), target);
    let short = |target: String, path: &str| (target, path.to_owned());
    for (target, path) in [
        same(format!("/{}", "a".repeat(16_000))),
        same(format!("/{}", "a/".repeat(8000))),
        (format!("/{}{}", "a/".repeat(4000), "../".repeat(2600)), format!("/{}", "a/".repeat(1400))),
        short(format!("/{}", "a/../".repeat(3200)), "/"),
        short(format!("/{}", "%2e%2E/".repeat(2300)), "/"),
        short(format!("/x?{}", "a&".repeat(8000)), "/x"),
        short(format!("/{}x", "\t".repeat(16_000)), "/x"),
        short(format!("//{}/x", "a.".repeat(100)), "/x"),
        short(format!("//{}@h/x", "@:".repeat(8000)), "/x"),
    ] {
        // The best of three: this computer can have other work.
        let times = [(); 3].map(|()| {
            let started = Instant::now();
            let url = RequestUrl::parse(&target, "https://asb");
            let time = started.elapsed();
            assert_eq!(url.unwrap().path, path, "{}", &target[..16]);
            time
        });
        let time = times.into_iter().min().unwrap();
        assert!(time < Duration::from_millis(100), "{}: {time:?}", &target[..16]);
    }
}

#[test]
fn a_client_goes_to_the_host_the_port_and_the_path_of_new_url() {
    let web = tls::web_client(&Env::new()).unwrap();
    compare(rows("clientUrls").iter().map(|row| {
        let got = Target::of_url(str(&row[0]), &web);
        (row[0].to_string(), json!(got.map(|(target, path)| (target.host, target.port, path))), row[1].clone())
    }));
}

#[test]
fn gunzip_has_the_limit_and_the_faults_of_node() {
    compare(rows("gunzip").iter().map(|row| {
        let data = BASE64_STANDARD.decode(str(&row[1])).unwrap();
        (str(&row[0]).into(), gunzip(&data, 100).map(|text| latin1(&text)).into(), row[2].clone())
    }));
}

#[cfg(unix)]
/// A server that sends the steps after the first bytes of the client.
async fn raw_server(steps: &'static [Value]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::task::spawn_local(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0; 4096]).await;
        for step in steps {
            if let Some(text) = step.as_str() {
                let _ = stream.write_all(&bytes_of(text)).await;
            } else if let Some(ms) = step.as_u64() {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            } else if step["fin"] == true {
                let _ = stream.shutdown().await;
            } else {
                stream.set_zero_linger().unwrap();
                return;
            }
        }
        // The client ends the connection.
        while let Ok(1..) = stream.read(&mut [0; 4096]).await {}
    });
    port
}

fn get(path: &str) -> Call {
    let limits = Limits { total: Some(Duration::from_secs(5)), ..Limits::default() };
    Call { method: "GET", path: path.into(), headers: Vec::new(), body: None, limits }
}

/// The result of a request: the status, the tag, and the body, or the error.
async fn result(target: &Target, call: Call) -> Value {
    let reply = async {
        let mut reply = send(target, call).await?;
        let body = latin1(&reply.bytes(usize::MAX).await?);
        Ok::<_, ClientError>(
            json!({ "status": reply.status, "etag": reply.header("etag").unwrap_or_default(), "body": body }),
        )
    };
    reply.await.unwrap_or_else(|error| json!({ "code": error.code, "message": error.message }))
}

#[cfg(unix)]
#[test]
fn the_client_has_the_results_and_the_errors_of_node() {
    local(async {
        // The text of an error of the system is not here.
        let coded = |result: Value| result.get("code").map_or(result.clone(), |code| json!({ "code": code }));
        let mut results = Vec::new();
        for row in rows("replies") {
            let port = raw_server(row["steps"].as_array().unwrap()).await;
            results.push((
                str(&row["name"]).into(),
                coded(result(&Target::loopback(port), get("/a")).await),
                row["result"].clone(),
            ));
        }
        for row in rows("refused") {
            let host = str(&row[0]);
            let target = Target { host: host.into(), ..Target::loopback(1) };
            results.push((host.into(), coded(result(&target, get("/")).await), row[1].clone()));
        }
        compare(results);
        assert!(!send(&Target::loopback(1), get("/")).await.unwrap_err().handed_off);
        let port = send(&Target { port: 70000, ..Target::loopback(1) }, get("/")).await.unwrap_err();
        assert_eq!(
            (&*port.code, &*port.message),
            ("ERR_SOCKET_BAD_PORT", "Port should be >= 0 and < 65536. Received type number (70000).")
        );
    });
}

/// A server that answers one request with an empty reply. It gives the bytes that came, or `None` when no client came.
async fn recorder() -> (u16, Rc<RefCell<Option<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Rc::<RefCell<Option<String>>>::default();
    let text = seen.clone();
    tokio::task::spawn_local(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        text.borrow_mut().get_or_insert_default();
        let mut buffer = [0; 4096];
        while !text.borrow().as_ref().unwrap().contains("\r\n\r\n") {
            let count = stream.read(&mut buffer).await.unwrap();
            assert!(count > 0);
            *text.borrow_mut().as_mut().unwrap() += &latin1(&buffer[..count]).replace(&format!(":{port}"), ":<port>");
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    });
    (port, seen)
}

/// A request with its header lines in lower case and in order.
fn sorted(text: &str) -> Value {
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let mut lines: Vec<String> = head
        .split("\r\n")
        .skip(1)
        .map(|line| line.split_once(':').unwrap())
        .map(|(name, value)| format!("{}:{value}", name.to_lowercase()))
        .collect();
    lines.sort();
    json!([head.split("\r\n").next(), lines, body])
}

#[test]
fn a_path_and_a_header_go_out_or_give_the_error_of_node_with_no_connection() {
    local(async {
        let mut results = Vec::new();
        for row in rows("requests") {
            let (port, seen) = recorder().await;
            let headers = row[1].as_object().unwrap().iter();
            let names = ["x-a", "host", "connection"];
            let headers = headers
                .map(|(name, value)| (names.into_iter().find(|item| item == name).unwrap(), str(value).to_owned()));
            let call = Call { headers: headers.collect(), ..get(str(&row[0])) };
            let got = result(&Target::loopback(port), call).await;
            let seen = seen.borrow().as_deref().map_or(Value::Null, sorted);
            let wanted = row[3].as_str().map_or(Value::Null, sorted);
            results.push((format!("{} {}", row[0], row[1]), json!([got, seen]), json!([row[2], wanted])));
        }
        compare(results);
    });
}

#[test]
fn a_post_with_no_body_says_so_and_a_get_has_no_length() {
    local(async {
        for (method, body, length) in [
            ("GET", None, None),
            ("POST", None, Some("content-length: 0")),
            ("POST", Some("abc"), Some("content-length: 3")),
        ] {
            let (port, seen) = recorder().await;
            let body = body.map(|body| body.to_owned().into());
            send(&Target::loopback(port), Call { method, body, ..get("/a?b") }).await.unwrap();
            let seen = seen.borrow().as_deref().unwrap().to_lowercase();
            assert!(seen.starts_with(&format!("{} /a?b http/1.1\r\n", method.to_lowercase())), "{seen}");
            assert_eq!(seen.lines().find(|line| line.starts_with("content-length")), length, "{method}");
        }
    });
}

pub fn identity(names: &[&str]) -> tls::Identity {
    let part = |name: &str, key: &str| BASE64_STANDARD.decode(str(&VALUES["certificates"][name][key])).unwrap();
    let chain = names.iter().map(|name| part(name, "cert").into()).collect();
    tls::Identity {
        chain,
        key: tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer::from(part(names[0], "key")).into(),
    }
}

fn web(trusted: &[&str]) -> Security {
    let certificates: Vec<_> = trusted.iter().map(|name| identity(&[name]).chain.remove(0)).collect();
    Security::Web(tls::client_with_ca(&certificates).unwrap())
}

#[test]
fn a_certificate_fault_has_the_code_and_the_text_of_node() {
    local(async {
        let mut results = Vec::new();
        for row in rows("checks") {
            let [chain, trusted] =
                [0, 1].map(|index| row[index].as_array().unwrap().iter().map(str).collect::<Vec<_>>());
            // The unit test in `tls.rs` has the rows with a key or a certificate that a server of rustls does not take.
            let Ok(config) = tls::server_config(&identity(&chain)) else { continue };
            let server = Server::listen(([127, 0, 0, 1], 0).into(), ServerSettings::GATEWAY, Some(config), ok);
            let server = server.await.unwrap();
            let port = server.address().port().into();
            let target = Target { host: "localhost".into(), port, security: web(&trusted) };
            // An allowed difference has its own result after the one of Node.js.
            let wanted = row.get(3).unwrap_or(&row[2]).clone();
            results.push((format!("{} {}", row[0], row[1]), result(&target, get("/")).await, wanted));
        }
        assert!(!results.is_empty(), "{}", results.len());
        compare(results);
    });
}

async fn ok(_: Request, response: Response) {
    response.send(Reply::new(200).sized("ok"));
}

#[test]
fn the_file_of_node_extra_ca_certs_adds_the_certificates_of_node() {
    local(async {
        let config = tls::server_config(&identity(&["good"])).unwrap();
        let server = Server::listen(([127, 0, 0, 1], 0).into(), ServerSettings::GATEWAY, Some(config), ok);
        let port = server.await.map(|server| (server.address().port().into(), server)).unwrap();
        let file = std::env::temp_dir().join(format!("asb-extra-ca-{}.pem", std::process::id()));
        let extra = Env::from([("NODE_EXTRA_CA_CERTS".into(), file.to_str().unwrap().into())]);
        let mut results = Vec::new();
        for row in rows("extras") {
            if let Some(text) = row[1].as_str() {
                std::fs::write(&file, text).unwrap();
            }
            let web = tls::web_client(&extra).unwrap();
            let target = Target { host: "localhost".into(), port: port.0, security: Security::Web(web) };
            let got = result(&target, get("/")).await;
            let got = if got["status"] == 200 { "200".into() } else { got["code"].clone() };
            results.push((str(&row[0]).into(), got, row[2].clone()));
            let _ = std::fs::remove_file(&file);
        }
        compare(results);
    });
}

/// Node.js trusts each certificate, or more roots, with these variables. ASB never does.
#[test]
fn no_variable_of_node_turns_the_check_of_a_certificate_off() {
    local(async {
        let config = tls::server_config(&identity(&["good"])).unwrap();
        let server = Server::listen(([127, 0, 0, 1], 0).into(), ServerSettings::GATEWAY, Some(config), ok);
        let server = server.await.unwrap();
        for (name, value) in
            [("NODE_TLS_REJECT_UNAUTHORIZED", "0"), ("NODE_USE_SYSTEM_CA", "1"), ("NODE_OPTIONS", "--use-system-ca")]
        {
            let web = tls::web_client(&Env::from([(name.into(), value.into())])).unwrap();
            let port = server.address().port().into();
            let target = Target { host: "localhost".into(), port, security: Security::Web(web) };
            let got = result(&target, get("/")).await;
            assert_eq!(got["code"], "UNABLE_TO_VERIFY_LEAF_SIGNATURE", "{name}");
        }
    });
}
