//! The two-way wire test: this port against the real modules of 1.26.0 under Bun (`fixtures/bridge-peer.mjs`), with the same config folder, the same
//! guard database, and random exchanges from a seed. It needs Bun and the baseline:
//! `ASB_BASELINE=<baseline folder> cargo test -p asb-bridge --test baseline wire -- --ignored`. `ASB_SEED` gives other exchanges.

use std::cell::{Cell, RefCell};
use std::io;
use std::process::Stdio;
use std::rc::Rc;

use asb_bridge::guard::{admit, create_peer_guard};
use asb_bridge::outbound::{
    Binding, ExactReceipt, OutboundHandlers, outbound_server, refresh_receiver, request_receiver,
    send_bound_via_receiver, send_via_receiver,
};
use asb_bridge::peer::{Frame, Peer, SendError, SendOptions, inbox, peers, register, send_frames, socket_path};
use asb_bridge::platform::outbox_path;
use asb_core::js::{self, Lossless};
use asb_core::platform::Platform;
use asb_core::process::{random_hex, random_uuid, start_with};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::support::{Frames, collect, identity, make_dir, pause, run, temporary, text, until};

/// mulberry32, as in the generators
struct Random(u32);

impl Random {
    fn below(&mut self, max: usize) -> usize {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        (t ^ (t >> 14)) as usize % max
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

struct Baseline {
    _child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    session: String,
    address: String,
}

impl Baseline {
    async fn start(root: &str, token: &str) -> Self {
        assert!(std::env::var_os("ASB_BASELINE").is_some(), "set ASB_BASELINE");
        let mut command = Command::new("bun");
        command.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bridge-peer.mjs")).args([root, token]);
        // The modules read no other home than this one.
        command.env("CODEX_HOME", format!("{root}/codex")).env("HOME", root).kill_on_drop(true);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = start_with(&mut command, Command::as_std_mut, Command::spawn).unwrap();
        let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let mut peer = Self {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout).lines(),
            session: String::new(),
            address: String::new(),
        };
        let hello = peer.answer().await.to_value();
        peer.session = hello["sessionId"].as_str().unwrap().into();
        peer.address = hello["address"].as_str().unwrap().into();
        peer
    }

    async fn answer(&mut self) -> Lossless {
        let line = self.stdout.next_line().await.unwrap().expect("the baseline ended");
        js::parse_lossless(&line).unwrap()
    }

    /// The whole answer: `{ value }`, or `{ error, refused }`.
    async fn ask(&mut self, command: &str, values: &[(&str, Lossless)]) -> Lossless {
        let head = ("command", Lossless::from(json!(command)));
        let fields = [head].into_iter().chain(values.iter().cloned());
        let request = Lossless::Object(fields.map(|(key, value)| (key.into(), value)).collect());
        self.stdin.write_all((js::stringify_lossless(&request) + "\n").as_bytes()).await.unwrap();
        self.answer().await
    }

    async fn value(&mut self, command: &str, values: &[(&str, Lossless)]) -> Lossless {
        let answer = self.ask(command, values).await;
        answer.get("value").unwrap_or_else(|| panic!("{command}: {answer:?}")).clone()
    }
}

#[derive(Default)]
struct Handlers {
    is_closed: Cell<bool>,
    requests: Cell<usize>,
    receipts: RefCell<Vec<ExactReceipt>>,
}

impl OutboundHandlers for Handlers {
    fn can_write(&self, _: &[Frame]) -> io::Result<bool> {
        Ok(!self.is_closed.get())
    }

    fn on_request(&self) -> io::Result<()> {
        self.requests.set(self.requests.get() + 1);
        Ok(())
    }

    fn on_receipt(&self, receipt: &ExactReceipt) -> io::Result<usize> {
        self.receipts.borrow_mut().push(receipt.clone());
        Ok(receipt.msg_ids.len())
    }
}

fn object(value: &Lossless) -> Value {
    js::stringify_lossless(value).into()
}

/// The answer that the baseline program gives for the same result.
fn outcome(result: Result<Lossless, SendError>) -> Value {
    let answer = match result {
        Ok(value) => Lossless::Object([("value".into(), value)].into_iter().collect()),
        Err(error) => {
            let is_refused = matches!(error, SendError::Refused(_));
            json!({ "error": error.to_string(), "refused": is_refused }).into()
        }
    };
    object(&answer)
}

fn row_json(peer: &Peer) -> Value {
    let mut row = json!({ "pid": peer.pid, "sessionId": peer.session_id, "messagingSocketPath": peer.messaging_socket_path,
        "name": peer.name.to_string_lossy(), "cwd": peer.cwd.to_string_lossy(), "status": peer.status.to_string_lossy(), "peerProtocol": 1,
        "procStart": peer.proc_start, "entrypoint": peer.entrypoint, "peerFeatures": peer.peer_features });
    row["startedAt"] = js::number(peer.started_at.unwrap());
    row
}

fn with(value: &Value, key: &str, change: Value) -> Value {
    let mut value = value.clone();
    value[key] = change;
    value
}

fn json(value: impl Into<Value>) -> Lossless {
    value.into().into()
}

/// Writes the parts with a pause after some of them, and gives the reply until the end of the connection.
async fn raw(path: &str, bytes: &[u8], random: &mut Random) -> String {
    let mut socket = UnixStream::connect(path).await.unwrap();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (part, next) = rest.split_at((1 + random.below(300)).min(rest.len()));
        if socket.write_all(part).await.is_err() {
            break;
        }
        rest = next;
        if random.below(12) == 0 {
            pause(1).await;
        }
    }
    let _ = socket.shutdown().await;
    let mut reply = Vec::new();
    let _ = socket.read_to_end(&mut reply).await;
    String::from_utf8(reply).unwrap()
}

async fn exchanges(token: &str, seed: u32, count: usize) {
    let folder = temporary("asb-wire-");
    let root = text(folder.path());
    let config = format!("{root}/claude");
    for name in ["ts", "rs", "codex"] {
        make_dir(&format!("{root}/{name}"));
    }
    let mut other = Baseline::start(&root, token).await;
    let frames = Frames::default();
    let own_token = Some(token).filter(|token| !token.is_empty());
    let own = inbox(&format!("{root}/rs"), collect(&frames), None, own_token).unwrap();
    let session = random_uuid();
    let identity = identity(std::process::id(), &format!("{root}/codex"));
    let registration =
        register(&config, &session, &own.address, &root, "idle", own_token.map(str::to_owned), identity).await.unwrap();
    let handlers = Rc::new(Handlers::default());
    let path = |address: &str| socket_path(address).unwrap();
    let out = |address: &str| outbox_path(&path(address), Platform::CURRENT).unwrap();
    let outbox = outbound_server(&out(&own.address), &config, &own.address, None, handlers.clone()).unwrap();
    let database = Connection::open(format!("{root}/guard.sqlite")).unwrap();
    database.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    create_peer_guard(&database).unwrap();
    let model = Connection::open_in_memory().unwrap();
    create_peer_guard(&model).unwrap();

    let table: Vec<Lossless> = js::parse(include_str!("../fixtures/bridge-transport.json")).unwrap()["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| js::parse_lossless(row[0].as_str().unwrap()).unwrap())
        .collect();
    let row = |id: &str| peers(&config).unwrap().into_iter().find(|peer| peer.session_id == id).unwrap();
    let (mine, theirs) = (row(&session), row(&other.session));
    let target = |peer: &Peer, address: &str| {
        let receipt = json!({ "msgV": 1, "type": "control", "from": address, "action": "peer_message_status",
            "orig_msg_id": "7568b073-35bf-47a4-95d8-15ad095c4b31", "status": "held" });
        json!({ "sessionId": peer.session_id, "socketPath": peer.messaging_socket_path, "procStart": peer.proc_start, "frames": [receipt] })
    };
    let home = text(std::fs::canonicalize(format!("{config}/sessions")).unwrap());
    let binding = |peer: &Peer, id: &str| {
        json!({ "registryHome": home, "runtimeSessionId": peer.session_id, "pid": peer.pid, "procStart": peer.proc_start,
            "messagingSocketPath": peer.messaging_socket_path, "msgId": id, "expiresAtMs": js::now_ms() + 60_000 })
    };
    let mut random = Random(seed);
    let mut now = js::now_ms();
    let mut counts = [0; 7];
    for step in 0..count {
        let kind = random.below(counts.len());
        counts[kind] += 1;
        let place = format!("seed {seed}, step {step}, kind {kind}");
        match kind {
            // The same frames in both directions: each side gets what its own check makes of them.
            0 | 1 => {
                let list: Vec<Lossless> = (0..1 + random.below(4)).map(|_| random.pick(&table).clone()).collect();
                let values = Lossless::Array(list.clone());
                let checked = other.value("parse", &[("list", values.clone())]).await;
                let Lossless::Array(checked) = checked else { panic!("{place}") };
                let own_checked: Vec<Lossless> = list
                    .iter()
                    .map(|frame| Frame::parse(frame).unwrap().map_or(Lossless::Null, |frame| frame.value().clone()))
                    .collect();
                let texts = |list: &[Lossless]| list.iter().map(js::stringify_lossless).collect::<Vec<_>>();
                assert_eq!(texts(&own_checked), texts(&checked), "{place}");
                let wanted: Vec<Lossless> = checked.into_iter().filter(|frame| *frame != Lossless::Null).collect();
                let (sent, got) = if kind == 0 {
                    let sent = send_frames(&config, &theirs, &list, SendOptions::default()).await;
                    let Lossless::Array(got) = other.value("frames", &[]).await else { panic!("{place}") };
                    (outcome(sent.map(json)), got)
                } else {
                    let sent = other.ask("send", &[("to", json(&*session)), ("list", values)]).await;
                    let got = frames.borrow_mut().drain(..).map(|frame| frame.value().clone()).collect();
                    (object(&sent), got)
                };
                // Both sides have the same burst limit, and a refused send writes nothing.
                if sent.as_str().unwrap().contains("Too many messages") {
                    assert_eq!(got, [], "{place}");
                } else {
                    assert_eq!((sent.as_str().unwrap(), texts(&got)), ("{\"value\":true}", texts(&wanted)), "{place}");
                }
            }
            // The same bytes to both inboxes, cut into parts: lines that are no frame, no JSON, too long, or joined.
            2 => {
                let mut bytes = match random.below(4) {
                    0 => String::new(),
                    _ if token.is_empty() => String::new(),
                    1 => format!("{{\"type\":\"auth\",\"token\":\"{}\"}}\n", "0".repeat(32)),
                    _ => format!("{{\"type\":\"auth\",\"token\":\"{token}\"}}\n"),
                }
                .into_bytes();
                for _ in 0..random.below(8) {
                    match random.below(30) {
                        0 => bytes.extend_from_slice(b"no json\n"),
                        1 => bytes.push(b'\n'),
                        2 => bytes.extend_from_slice(b"\"\xff\xe2\x82\"\n"),
                        3 => bytes.extend_from_slice(
                            &[b" ".repeat(1_048_576 - 2 + random.below(3)), b"{}\n".to_vec()].concat(),
                        ),
                        _ => bytes.extend_from_slice((js::stringify_lossless(random.pick(&table)) + "\n").as_bytes()),
                    }
                }
                if random.below(5) == 0 {
                    bytes.pop();
                }
                let seed = random.0;
                for address in [&own.address, &other.address] {
                    assert_eq!(raw(&path(address), &bytes, &mut Random(seed)).await, "", "{place}");
                }
                let Lossless::Array(theirs) = other.value("frames", &[]).await else { panic!("{place}") };
                let mine: Vec<Lossless> = frames.borrow_mut().drain(..).map(|frame| frame.value().clone()).collect();
                assert_eq!(mine, theirs, "{place}");
            }
            // The same wrong or good request to both outboxes, each asked by the other side.
            3 => {
                let id = random_uuid();
                let change = random.below(12);
                let build = |sender: &str, peer: &Peer| {
                    let request = target(peer, sender);
                    let message = json!({ "msgV": 1, "type": "control", "from": sender, "action": "notify_when_idle", "msg_id": id });
                    let bound = json!({ "binding": binding(peer, &id), "frames": [message] });
                    match change {
                        0 => request,
                        1 => with(&request, "sessionId", json!(id)),
                        2 => with(&request, "procStart", json!(null)),
                        3 => with(&request, "frames", json!([])),
                        4 => with(&request, "frames", target(peer, "uds:/other")["frames"].clone()),
                        5 => bound,
                        6 => with(&bound, "extra", json!(1)),
                        7 => with(&bound, "binding", with(&bound["binding"], "expiresAtMs", json!(1))),
                        8 => with(&bound, "binding", with(&bound["binding"], "procStart", json!("1"))),
                        9 => json!({ "type": "refresh", "more": 1 }),
                        10 => {
                            json!({ "exactReceipt": { "runtimeSessionId": id, "pid": 7, "procStart": "1", "reference": "asb:x", "msgIds": [id, id],
                            "status": "denied" } })
                        }
                        _ => json!([request]),
                    }
                };
                let asked = build(&other.address, &mine).into();
                let theirs_reply = request_receiver(&config, &theirs.process(), &asked, None, false).await;
                let asked = build(&own.address, &theirs).into();
                let my_reply = other.ask("request", &[("to", json(&*session)), ("request", asked)]).await;
                assert_eq!(outcome(theirs_reply), object(&my_reply), "{place}, change {change}");
                let state = other.value("state", &[]).await.to_value();
                let mine: Vec<Vec<String>> =
                    handlers.receipts.borrow_mut().drain(..).map(|receipt| receipt.msg_ids).collect();
                let theirs: Vec<Value> =
                    state["receipts"].as_array().unwrap().iter().map(|receipt| receipt["msgIds"].clone()).collect();
                assert_eq!(json!(mine), json!(theirs), "{place}");
                assert_eq!(state["requests"], handlers.requests.get(), "{place}");
                until(|| (frames.borrow_mut().drain(..).count() == usize::from(matches!(change, 0 | 5))).then_some(()))
                    .await;
                let Lossless::Array(got) = other.value("frames", &[]).await else { panic!("{place}") };
                assert_eq!(got.len(), usize::from(matches!(change, 0 | 5)), "{place}");
            }
            // The functions of the asking side, with a receiver that is open or that stops.
            4 => {
                let is_open = random.below(3) > 0;
                handlers.is_closed.set(!is_open);
                other.value("open", &[("open", json(is_open))]).await;
                let id = random_uuid();
                let list = |address: &str| {
                    let frame = json!({ "msgV": 1, "type": "control", "from": address, "action": "notify_when_idle", "msg_id": id });
                    Lossless::from(json!([frame]))
                };
                let (their_list, my_list) = (list(&other.address), list(&own.address));
                let Lossless::Array(their_frames) = &their_list else { unreachable!() };
                let (mine_result, theirs_result) = match random.below(3) {
                    0 => (
                        send_via_receiver(&config, &theirs, &mine, their_frames).await.map(json),
                        other
                            .ask(
                                "via",
                                &[("through", json(&*session)), ("to", json(&*theirs.session_id)), ("list", my_list)],
                            )
                            .await,
                    ),
                    1 => {
                        let bound = Binding::parse(&binding(&mine, &id).into()).unwrap();
                        let asked = [
                            ("through", json(&*session)),
                            ("binding", binding(&theirs, &id).into()),
                            ("list", my_list),
                        ];
                        (
                            send_bound_via_receiver(&config, &theirs, &bound, their_frames).await.map(json),
                            other.ask("bound", &asked).await,
                        )
                    }
                    _ => (
                        refresh_receiver(&config, &theirs).await.map(|()| Lossless::Null),
                        other.ask("refresh", &[("to", json(&*session))]).await,
                    ),
                };
                assert_eq!(outcome(mine_result), object(&theirs_result), "{place}");
                handlers.is_closed.set(false);
                other.value("open", &[("open", json(true))]).await;
                pause(5).await;
                frames.borrow_mut().clear();
                other.value("frames", &[]).await;
            }
            // Both open the same database in turn.
            5 => {
                for _ in 0..10 {
                    now += *random.pick(&[0, 1, 500, 2000, 30_000, -1500]);
                    let (sender, body) = (*random.pick(&["a", "b", "é"]), *random.pick(&["one", "two", "three", "😀"]));
                    let chain = vec!["c".repeat(24); *random.pick(&[0, 1, 10, 29])];
                    let own_hop = (random.below(2) == 0).then(|| "c".repeat(24));
                    let wanted = admit(&model, sender, body, &chain, own_hop.as_deref(), now).unwrap();
                    let got = if random.below(2) == 0 {
                        json!(admit(&database, sender, body, &chain, own_hop.as_deref(), now).unwrap())
                    } else {
                        let values = [
                            ("now", json(now)),
                            ("sender", json(sender)),
                            ("text", json(body)),
                            ("chain", json(chain)),
                            ("own", json(own_hop)),
                        ];
                        other.value("admit", &values).await.to_value()
                    };
                    assert_eq!(got, json!(wanted), "{place}");
                }
            }
            // The rows of both, after a new status.
            _ => {
                let status = *random.pick(&["idle", "busy", "unknown"]);
                if random.below(2) == 0 {
                    registration.update(status, false).unwrap();
                } else {
                    other.value("update", &[("status", json(status))]).await;
                }
                let seen = other.value("peers", &[]).await.to_value();
                let mut rows = peers(&config).unwrap();
                rows.sort_by_key(|peer| peer.pid);
                assert_eq!(rows.len(), 2, "{place}");
                assert_eq!(json!(rows.iter().map(row_json).collect::<Vec<_>>()), seen, "{place}");
            }
        }
    }
    eprintln!("wire exchanges of each kind: {counts:?}");
    other.value("close", &[]).await;
    assert_eq!(peers(&config).unwrap().len(), 1);
    registration.close().unwrap();
    outbox.close().await.unwrap();
    own.close().await.unwrap();
    // No side leaves a file of its own.
    for name in ["ts", "rs", "claude/sessions"] {
        assert_eq!(
            asb_core::folder::read_dir_sorted(format!("{root}/{name}")).unwrap(),
            Vec::<String>::new(),
            "{name}"
        );
    }
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn random_exchanges_with_the_baseline_modules() {
    let seed = std::env::var("ASB_SEED").map_or(20_261_224, |seed| seed.parse().unwrap());
    run(exchanges("", seed, 200));
    run(exchanges(&random_hex(16), seed + 1, 200));
}
