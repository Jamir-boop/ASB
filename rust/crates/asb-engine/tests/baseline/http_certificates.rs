//! Certificates, keys, and their files that no usual program makes, against `fixtures/http-certificates.json`, which
//! `fixtures/make-http-certificates.mjs` made with Node.js 24.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use asb_core::js;
use asb_core::platform::Env;
use asb_engine::http::{Call, Limits, Reply, Security, Server, ServerSettings, Target, send, tls};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::sign::{CertifiedKey, SingleCertAndKey};
use tokio_rustls::rustls::version::{TLS12, TLS13};

use crate::http::{compare, local, str};

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/http-certificates.json");
    let file = std::env::var("ASB_HTTP_CERTIFICATES").unwrap_or_else(|_| default.into());
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
});

fn rows(table: &str) -> &'static [Value] {
    VALUES[table].as_array().unwrap()
}

fn bytes(value: &Value) -> Vec<u8> {
    BASE64_STANDARD.decode(str(value)).unwrap()
}

fn der(place: &Value) -> Vec<u8> {
    bytes(&VALUES["ders"][place.as_u64().unwrap() as usize])
}

fn certificates(places: &Value) -> Vec<CertificateDer<'static>> {
    places.as_array().unwrap().iter().map(|place| der(place).into()).collect()
}

async fn status(port: u16, security: Security) -> Value {
    let limits = Limits { total: Some(Duration::from_secs(20)), ..Limits::default() };
    let call = Call { method: "GET", path: "/".into(), headers: Vec::new(), body: None, limits };
    let reply = send(&Target { host: "localhost".into(), port: port.into(), security }, call).await;
    reply.map_or_else(|error| json!([error.code, error.message]), |reply| reply.status.into())
}

/// A server of this version that sends its certificates as they are, and answers one request.
async fn server(chain: Vec<CertificateDer<'static>>, key: Vec<u8>, is_1_3: bool) -> u16 {
    #[allow(deprecated)]
    let provider = Arc::new(ring::default_provider());
    let key = provider.key_provider.load_private_key(PrivatePkcs8KeyDer::from(key).into()).unwrap();
    let own = Arc::new(SingleCertAndKey::from(CertifiedKey::new(chain, key)));
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[if is_1_3 { &TLS13 } else { &TLS12 }])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(own);
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::task::spawn_local(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let Ok(mut stream) = acceptor.accept(stream).await else { return };
        let _ = stream.read(&mut [0; 4096]).await;
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
        let _ = stream.shutdown().await;
    });
    port
}

#[test]
fn a_chain_has_the_result_of_node_in_both_versions_of_tls() {
    let checks = rows("checks");
    // The parts of the table run at the same time, each on its own thread.
    let part = |start: usize| {
        local(async {
            let mut results = Vec::new();
            for row in checks.iter().skip(start).step_by(4) {
                for (is_1_3, place) in [(true, 4), (false, 5)] {
                    let port = server(certificates(&row[1]), der(&row[3]), is_1_3).await;
                    let web = tls::client_with_ca(&certificates(&row[2])).unwrap();
                    let got = status(port, Security::Web(web)).await;
                    // An allowed difference has its own result, and the entry that allows it, after the ones of Node.js.
                    let wanted = row.get(place + 2).unwrap_or(&row[place]).clone();
                    results.push((format!("{} (TLS 1.3: {is_1_3})", str(&row[0])), got, wanted));
                }
            }
            results
        })
    };
    let results = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4).map(|start| scope.spawn(move || part(start))).collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect::<Vec<_>>()
    });
    compare(results);
}

/// Node.js takes a mark of the byte order before each certificate, so the second one of a file is not lost.
#[test]
fn a_mark_before_the_second_certificate_keeps_it() {
    let row = rows("files").iter().find(|row| row[0] == "certificate: a mark and a second one").unwrap();
    assert_eq!(tls::Identity::from_pem(&bytes(&row[1]), &bytes(&row[2])).unwrap().chain.len(), 2);
}

/// The TLS crate has no such name of a server, and Node.js takes it: here the system gives an address for it.
#[test]
fn a_host_that_the_tls_crate_does_not_know_gives_a_fault_of_tls() {
    local(async {
        let good = rows("checks").iter().find(|row| row[0] == "good").unwrap();
        let port = server(certificates(&good[1]), der(&good[3]), true).await;
        let security = Security::Web(tls::client_with_ca(&certificates(&good[2])).unwrap());
        let call = Call { method: "GET", path: "/".into(), headers: Vec::new(), body: None, limits: Limits::default() };
        let reply = send(&Target { host: "127.1".into(), port: port.into(), security }, call).await;
        let expected = if cfg!(windows) { "ENOTFOUND" } else { "EPROTO" };
        assert_eq!(reply.err().unwrap().code, expected);
    });
}

#[test]
fn the_files_with_a_key_and_a_certificate_start_the_listener_as_in_node() {
    local(async {
        let mut results = Vec::new();
        for row in rows("files") {
            let read = tls::Identity::from_pem(&bytes(&row[1]), &bytes(&row[2]));
            let is_unreadable = read.as_ref().is_err_and(|error| *error == tls::BadIdentity::Certificate);
            let start = async || {
                let identity = read.ok()?;
                let config = tls::server_config(&identity).ok()?;
                let server = Server::listen(
                    ([127, 0, 0, 1], 0).into(),
                    ServerSettings::GATEWAY,
                    Some(config),
                    |request, response| async move {
                        let pin = request.peer.certificate.as_deref().map(tls::fingerprint);
                        response.send(Reply::new(200).sized(pin.unwrap_or_default()));
                    },
                );
                let server = server.await.ok()?;
                // A member sends the same certificate, and has its pin.
                let pin = tls::fingerprint(&identity.chain[0]);
                let security =
                    Security::Pinned { config: tls::pinned_client(Some(&identity)).ok()?, fingerprint: pin.clone() };
                let limits = Limits { total: Some(Duration::from_secs(20)), ..Limits::default() };
                let call = Call { method: "GET", path: "/".into(), headers: Vec::new(), body: None, limits };
                let target = Target { security, ..Target::loopback(server.address().port()) };
                let body = send(&target, call).await.ok()?.bytes(100).await.ok()?;
                (body == pin.as_bytes()).then_some(())
            };
            let wanted = row.get(5).unwrap_or(&row[3]).clone();
            let starts = start().await.is_some();
            // An allowed form (D-46, D-51), which Node.js reads.
            let is_only_for_node = row.get(6).is_some_and(|entry| !str(entry).starts_with("D-41"));
            if !starts && !is_only_for_node {
                // The gateway shows its own text only when Node.js cannot read the certificate.
                results.push((format!("{}: is read", str(&row[0])), (!is_unreadable).into(), row[4].clone()));
            }
            results.push((str(&row[0]).into(), starts.into(), wanted));
        }
        compare(results);
    });
}

#[test]
fn the_file_of_node_extra_ca_certs_can_have_each_form_that_node_reads() {
    let folder = std::env::temp_dir().join(format!("asb-extra-certificates-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("extra.pem");
    let good = rows("checks").iter().find(|row| row[0] == "good").unwrap();
    // The whole list of a system, and one own root after it (D-06).
    let list = std::fs::read("/etc/ssl/certs/ca-certificates.crt").unwrap_or_default();
    let own_root = rows("extras").iter().find(|row| row[0] == "good").unwrap();
    let own = bytes(&own_root[1]);
    let after_list =
        json!(["the list of the system first", BASE64_STANDARD.encode([list, own].concat()), own_root[2], "200"]);
    local(async {
        let mut results = Vec::new();
        for row in rows("extras").iter().chain([&after_list]) {
            std::fs::write(&file, bytes(&row[1])).unwrap();
            let variables = row[2].as_object().unwrap();
            let is_without_effect =
                variables.contains_key("NODE_USE_SYSTEM_CA") || variables.contains_key("NODE_TLS_REJECT_UNAUTHORIZED");
            let place = |value: &Value| str(value).replace("<file>", file.to_str().unwrap());
            let env: Env = variables.iter().map(|(name, value)| (name.clone(), place(value))).collect();
            let port = server(certificates(&good[1]), der(&good[3]), true).await;
            let got = status(port, Security::Web(tls::web_client(&env).unwrap())).await;
            let got = if got == 200 { "200".into() } else { got[0].clone() };
            // Node.js trusts more roots, or each certificate, with these variables. ASB never does (D-06).
            let wanted = if is_without_effect {
                "UNABLE_TO_VERIFY_LEAF_SIGNATURE".into()
            } else {
                row.get(4).unwrap_or(&row[3]).clone()
            };
            results.push((str(&row[0]).into(), got, wanted));
        }
        compare(results);
    });
    std::fs::remove_dir_all(&folder).unwrap();
}
