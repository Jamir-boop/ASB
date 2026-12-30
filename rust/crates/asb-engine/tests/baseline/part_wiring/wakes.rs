//! A closed session of the Claude app that ASB starts with no window, over the whole switchboard (`desktop-wake.test.mjs`). The `claude` is a small
//! shell script that writes its record, as Claude Code does, and ends with its input. The test ends its turns.

use std::time::Instant;

use asb_core::process::{pid_alive, random_uuid};
use asb_core::resume::ResumeReply;
use asb_engine::group::{GroupServer as _, MemberMessage, PeerDevice};
use asb_engine::relay::{BindRequest, TargetBinder, Wake};
use asb_engine::targets::Identity;
use asb_engine::wake::{WAKE_NOTE, WakePlace, WakeSession};

use super::panics::put_wake_files;
use super::world::{Members, Rows, built, route, with_phone};
use super::*;
use crate::part_group::id;
use crate::part_programs::desktop_wake::{ASSISTANT, RESULT, cmdline, print};
use crate::part_relay::StandIn;

const MODEL: &str = "claude-made-up-5";
const CLAUDE: &str = "claude-desktop-code";
const A: &str = "aaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbb";

/// Files change what the program does: with `hold` it writes no record yet, with `crash` it ends before its record, and with `stay` it goes on after the
/// end of its input.
const PROGRAM: &str = r#"#!/bin/sh
echo $$ >> '<home>/runs'
session="$2"
[ -e '<home>/crash' ] && { /usr/bin/sleep 0.1; exit 1; }
while [ -e '<home>/hold' ]; do /usr/bin/sleep 0.02; done
read -r stat < "/proc/$$/stat"; set -- ${stat##*) }; shift 19
record='<home>/.claude/sessions'/$$
umask 077
printf '{"pid":%s,"procStart":"%s","sessionId":"%s","name":"wake-fake","entrypoint":"sdk-cli","kind":"interactive","status":"idle","statusUpdatedAt":1,"peerProtocol":1,"messagingSocketPath":"/made-up/%s.sock"}' $$ "$1" "$session" $$ > "$record.new"
/usr/bin/mv "$record.new" "$record.json"
while read -r _; do :; done
while [ -e '<home>/stay' ]; do /usr/bin/sleep 0.02; done
/usr/bin/rm -f "$record.json"
"#;

/// The machine `b` with one closed session of the Claude app that ASB can wake.
struct Wakes {
    world: World,
    row_id: String,
    external_id: String,
    cli_session_id: String,
}

fn fields<const N: usize>(row: &Value, names: [&str; N]) -> Value {
    names.map(|name| row.get(name).cloned().unwrap_or_default()).into_iter().collect()
}

impl Wakes {
    async fn new(change: impl FnOnce(&Home, &mut WakeOptions)) -> Self {
        Self::with(change, |_, _| {}).await
    }

    async fn with(
        change_wake: impl FnOnce(&Home, &mut WakeOptions),
        change: impl FnOnce(&Home, &mut SwitchboardOptions),
    ) -> Self {
        let (home, clock) = (Home::new(), TestClock::new());
        put_wake_files(&home);
        home.put("<home>/.config/Claude/claude-code/2.1.10/abc123/claude", PROGRAM, NOW, 0o755);
        let (external_id, cli_session_id) = (format!("local_{}", random_uuid()), random_uuid());
        let row_id = format!("{CLAUDE}:{external_id}");
        let thread = json!({ "id": row_id, "externalId": external_id, "provider": CLAUDE, "source": CLAUDE, "sourceId": CLAUDE,
            "title": "Made-up wake task", "cwd": home.at("work"), "cliSessionId": cli_session_id, "permissionMode": "plan", "model": MODEL,
            "updatedAtMs": NOW - 60_000 });
        let threads = Rows::new(RefCell::new(vec![thread]));
        let load_rows = built(&threads, &clock);
        let logs = Rc::<RefCell<Vec<String>>>::default();
        let world = World::of(home, clock.clone(), threads, |home, options| {
            with_phone(home, options);
            options.load_rows = Some(load_rows);
            options.machine =
                Rc::new(|| asb_core::activity::messages::Machine { machine_id: id("b"), name: "test".into() });
            let mut wake = WakeOptions {
                poll: Duration::from_millis(25),
                grace: Duration::from_millis(300),
                idle: Duration::from_secs(20),
                ..wake_options(home, &clock, &logs, options.parts.claude_registry.clone())
            };
            change_wake(home, &mut wake);
            options.wake = DesktopWake::new(wake);
            change(home, options);
        })
        .await;
        Self { world: World { logs, ..world }, row_id, external_id, cli_session_id }
    }

    fn runs(&self) -> Vec<u32> {
        self.world.home.read("runs").lines().map(|line| line.parse().unwrap()).collect()
    }

    /// The program of this start.
    async fn run(&self, count: usize) -> u32 {
        until("a start", || self.runs().len() == count).await;
        self.runs()[count - 1]
    }

    /// The turn of the last message.
    fn end_turn(&self, pid: u32) {
        print(pid, &format!("{ASSISTANT}{RESULT}"));
    }

    /// The input of the program closed after its turn.
    async fn until_stopping(&self) {
        until("the end of the turn", || {
            self.world.logs.borrow().iter().any(|line| line.contains("ends: the turn ended"))
        })
        .await;
    }

    async fn until_ended(&self, pid: u32) {
        until("the end of the program", || !pid_alive(pid) && !self.world.board.wake().is_running()).await;
    }

    async fn row(&self) -> Value {
        self.world.row(&self.row_id).await
    }

    async fn send(&self, text: &str) -> (u16, Value) {
        let body = json!({ "messageId": random_uuid().replace('-', ""), "text": text });
        self.world.post(&route(&self.row_id, "message"), &body).await
    }

    /// The process and the text of each message that the relay got.
    fn messages(&self) -> Vec<(u32, String)> {
        let calls = self.world.relay.calls.borrow();
        let sent = calls.iter().filter(|call| call[0] == "deliver");
        sent.map(|call| (call[1]["pid"].as_u64().unwrap() as u32, call[3]["text"].as_str().unwrap().to_owned()))
            .collect()
    }

    async fn open_agent(&self) -> Value {
        let body = json!({ "reference": format!("{CLAUDE}/{}", self.external_id), "configDir": self.world.home.at(".claude") });
        self.world.post("/api/agent/open-session", &body).await.1
    }

    fn owned(&self) -> Option<u32> {
        self.world.board.wake().owned_process(&self.cli_session_id)
    }

    fn put(&self, name: &str) {
        self.world.home.put(&format!("<home>/{name}"), "", NOW, 0o600);
    }

    /// The program ends with the wake.
    async fn stop(self) {
        for name in ["hold", "stay"] {
            self.world.home.remove(&format!("<home>/{name}"));
        }
        let runs = self.runs();
        self.world.board.wake().close();
        until("the end of the programs", || runs.iter().all(|pid| !pid_alive(*pid))).await;
        self.world.stop().await;
    }
}

const SENT: fn() -> (u16, Value) = || (200, json!({ "sent": true }));

/// 351. The command `asb agent open-session --wait` asks the same two routes.
#[test]
fn open_session_wakes_a_closed_local_desktop_row_and_then_gives_its_live_send_name() {
    run(async {
        let opened = Arc::<std::sync::Mutex<Vec<String>>>::default();
        let links = opened.clone();
        let wakes = Wakes::with(
            |_, _| {},
            |_, options| {
                options.open_tools.run_opener = Box::new(move |_, args, _| {
                    links.lock().unwrap().push(args.last().unwrap().to_string());
                    Ok(())
                });
            },
        )
        .await;
        let mut texts = vec![wakes.row().await.to_string()];
        assert_eq!(fields(&wakes.row().await, ["canWake", "canResume", "canOpen"]), json!([true, null, true]));
        assert!(!wakes.world.board.has_running_wake());
        assert_eq!(wakes.world.exported().await[0].get("canWake"), None);
        let reply = wakes.open_agent().await;
        assert_eq!(fields(&reply, ["result", "notes"]), json!(["opened", [WAKE_NOTE]]));
        texts.push(reply.to_string());
        let pid = wakes.run(1).await;
        assert!(wakes.world.board.has_running_wake());
        let reference = json!({ "reference": format!("{CLAUDE}/{}", wakes.external_id), "configDir": wakes.world.home.at(".claude") });
        for _ in 0..400 {
            let (_, resolved) = wakes.world.post("/api/agent/resolve-session", &reference).await;
            if resolved["sendName"] == "wake-fake" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // While it lives, an open answers live with the same name and starts nothing.
        let again = wakes.open_agent().await;
        assert_eq!(fields(&again, ["result", "sendName"]), json!(["live", "wake-fake"]));
        assert!(opened.lock().unwrap().is_empty(), "the app was not opened");
        assert_eq!(wakes.runs().len(), 1);
        assert!(cmdline(pid).ends_with(&["--permission-mode", "plan", "--model", MODEL].map(str::to_owned)));
        assert!(!cmdline(pid).join(" ").contains("made-up-key"));
        wakes.end_turn(pid);
        wakes.until_ended(pid).await;
        // The Open of the board opens the app; only a resume wakes.
        let (status, reply) = wakes.world.post(&route(&wakes.row_id, "open"), &json!({ "via": "resume" })).await;
        assert_eq!((status, &reply["method"]), (200, &json!("wake")));
        texts.push(reply.to_string());
        wakes.run(2).await;
        assert_eq!(wakes.world.post(&route(&wakes.row_id, "open"), &json!({})).await.0, 200);
        assert_eq!(*opened.lock().unwrap(), [format!("claude://code/continue?session={}", wakes.external_id)]);
        texts.extend(wakes.world.logs.borrow().clone());
        texts.push(wakes.world.export().await.to_string());
        assert!(!texts.concat().contains("made-up-key"));
        wakes.stop().await;
    });
}

/// 388
#[test]
fn without_the_wake_config_for_another_profile_or_off_linux_a_desktop_row_opens_in_the_app_as_before() {
    run(async {
        for variant in ["no-config", "other-profile", "windows"] {
            let opens = Arc::new(AtomicI64::new(0));
            let count = opens.clone();
            let wakes = Wakes::with(
                |home, options| match variant {
                    "no-config" => home.remove("<home>/.config/asb/wake.json"),
                    "windows" => options.platform = Platform::Windows,
                    _ => {
                        let config = json!({ "baseUrl": "http://127.0.0.1:9", "configDir": home.at("other") });
                        home.put("<home>/.config/asb/wake.json", &config.to_string(), NOW, 0o600);
                    }
                },
                |_, options| {
                    options.open_tools.run_opener = Box::new(move |_, _, _| {
                        count.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    });
                },
            )
            .await;
            assert_eq!(wakes.row().await.get("canWake"), None, "{variant}");
            assert_eq!(wakes.open_agent().await["result"], "opened", "{variant}");
            assert_eq!(opens.load(Ordering::SeqCst), 1, "{variant}");
            let resume = wakes.world.post(&route(&wakes.row_id, "open"), &json!({ "via": "resume" })).await;
            assert_eq!(resume.0, 500, "{variant}");
            assert!(wakes.runs().is_empty(), "{variant}");
            wakes.stop().await;
        }
    });
}

/// 525
#[test]
fn a_board_send_to_a_closed_desktop_row_wakes_it_once_and_sends_and_a_bind_in_the_grace_holds_the_process() {
    run(async {
        let wakes = Wakes::new(|_, options| options.grace = Duration::from_millis(800)).await;
        let row = wakes.row().await;
        assert_eq!(
            fields(&row, ["canWake", "canMessage", "messageReason", "canAttach"]),
            json!([true, true, null, true])
        );
        assert_eq!(wakes.send("Made-up relay fourteen").await, SENT());
        let pid = wakes.runs()[0];
        assert_eq!(wakes.messages(), [(pid, "Made-up relay fourteen".to_owned())]);
        // The binding names the hidden process and has no host ID: the relay checks that key against the record.
        assert_eq!(wakes.world.relay.calls.borrow()[0][1].get("hostSessionId"), None);
        wakes.end_turn(pid);
        tokio::time::sleep(Duration::from_millis(400)).await;
        let bound = wakes.world.board.bind(BindRequest {
            reference: row["reference"].as_str().unwrap().into(),
            message_id: random_uuid(),
            remaining_ms: 10_000,
            wake: Wake::IfPossible,
        });
        assert_eq!(bound.await.unwrap().pid, pid);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(wakes.owned(), Some(pid), "still owned after the first grace");
        wakes.end_turn(pid);
        wakes.until_stopping().await;
        assert_eq!(wakes.runs().len(), 1);
        assert!(!wakes.world.logs.borrow().concat().contains("made-up-key"));
        wakes.stop().await;
    });
}

/// 564
#[test]
fn a_bridge_resolve_bound_for_a_closed_desktop_row_wakes_it_and_binds_the_hidden_process() {
    run(async {
        let wakes = Wakes::new(|_, _| {}).await;
        let row = wakes.row().await;
        let (caller, message_id) = (random_uuid(), random_uuid());
        let record = json!({ "sessionId": caller, "name": "made-up-codex", "entrypoint": "codex-asb-bridge", "peerProtocol": 1,
            "messagingSocketPath": "/made-up/codex.sock" });
        wakes.world.home.record(4, "<home>/.claude", &record, NOW);
        let body = json!({ "caller": { "runtimeSessionId": caller, "configDir": wakes.world.home.at(".claude") }, "msgId": message_id,
            "reference": row["reference"], "remainingMs": 10_000, "hostCheck": true });
        let (_, reply) = wakes.world.post("/api/agent/resolve-bound", &body).await;
        assert_eq!(reply["ok"], true, "{reply}");
        let pid = wakes.runs()[0];
        assert_eq!(wakes.runs().len(), 1);
        let names = ["pid", "messagingSocketPath", "runtimeSessionId", "msgId", "hostSessionId"];
        let wanted = json!([pid, format!("/made-up/{pid}.sock"), wakes.cli_session_id, message_id, null]);
        assert_eq!(fields(&reply["binding"], names), wanted);
        wakes.stop().await;
    });
}

/// 590
#[test]
fn a_member_send_to_a_closed_desktop_row_wakes_it_and_sends() {
    run(async {
        let wakes = Wakes::new(|_, _| {}).await;
        wakes.world.scan().await;
        let reply = wakes.world.board.message_member(MemberMessage {
            thread_id: wakes.row_id.clone(),
            message_id: Some(json!("ab".repeat(16)).into()),
            text: Some(json!("Made-up member text").into()),
            files: None,
            device: PeerDevice { id: "phone-1".into(), name: "Pixel 9".into() },
            file_device_id: None,
            is_from_board: true,
        });
        let reply = reply.unwrap().await.unwrap();
        assert_eq!((reply.status, reply.body.to_value()), SENT());
        assert_eq!(wakes.messages(), [(wakes.runs()[0], "Made-up member text".to_owned())]);
        assert_eq!(wakes.runs().len(), 1);
        wakes.stop().await;
    });
}

/// 604
#[test]
fn a_second_send_during_the_wake_starts_no_second_process() {
    run(async {
        let wakes = Wakes::new(|_, _| {}).await;
        wakes.put("hold");
        wakes.world.scan().await;
        let go_on = async {
            wakes.run(1).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(wakes.messages().is_empty());
            wakes.world.home.remove("<home>/hold");
        };
        let (first, second, ()) = tokio::join!(wakes.send("Made-up first"), wakes.send("Made-up second"), go_on);
        assert_eq!([first, second], [SENT(), SENT()]);
        let pid = wakes.runs()[0];
        assert_eq!(wakes.runs().len(), 1);
        assert_eq!(wakes.messages().iter().map(|message| message.0).collect::<Vec<_>>(), [pid, pid]);
        wakes.stop().await;
    });
}

/// 619
#[test]
fn a_send_waits_while_the_hidden_process_stops_then_wakes_it_again_inside_the_budget() {
    run(async {
        let wakes = Wakes::new(|_, _| {}).await;
        wakes.put("stay");
        wakes.world.scan().await;
        assert_eq!(wakes.send("Made-up first").await, SENT());
        let first = wakes.runs()[0];
        wakes.end_turn(first);
        wakes.until_stopping().await;
        assert!(pid_alive(first), "stopping, not ended");
        let go_on = async {
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert_eq!((wakes.runs().len(), wakes.messages().len()), (1, 1), "it waits for the exit");
            wakes.world.home.remove("<home>/stay");
        };
        let (reply, ()) = tokio::join!(wakes.send("Made-up second"), go_on);
        assert_eq!(reply, SENT());
        let second = wakes.runs()[1];
        assert_eq!(wakes.runs().len(), 2);
        assert_eq!(wakes.messages().iter().map(|message| message.0).collect::<Vec<_>>(), [first, second]);
        wakes.stop().await;
    });
}

/// 640
#[test]
fn a_send_refuses_with_one_clear_text_when_the_budget_ends_and_when_the_process_stops_before_it_takes_the_message() {
    run(async {
        for (file, text) in [
            ("hold", "ASB could not start this session in time. Try again in a moment."),
            ("crash", "The session stopped before it took the message. Try again in a moment."),
        ] {
            let wakes = Wakes::with(|_, _| {}, |_, options| options.wake_wait = Duration::from_millis(1_500)).await;
            wakes.put(file);
            wakes.world.scan().await;
            let start = Instant::now();
            assert_eq!(wakes.send("Made-up text").await, (409, json!({ "error": text })));
            // The program with `hold` never registers: only the end of the wait gives the reply.
            let is_in_time = match file {
                "hold" => (1_250..4_000).contains(&start.elapsed().as_millis()),
                _ => start.elapsed() < Duration::from_millis(1_250),
            };
            assert!(is_in_time, "{file}: {:?}", start.elapsed());
            assert_eq!(wakes.runs().len(), 1, "{file}");
            assert!(wakes.messages().is_empty(), "{file}");
            wakes.stop().await;
        }
    });
}

/// 666
#[test]
fn at_the_wake_limit_a_send_gets_the_limit_text_at_once_and_starts_nothing() {
    run(async {
        use asb_engine::wake::WAKES_PER_HOUR;
        // The idle time is one of the clock of the wake.
        let short_idle = |_: &Home, options: &mut WakeOptions| {
            options.idle = Duration::from_millis(10);
            options.poll = Duration::from_millis(10);
            options.now = Arc::new(asb_core::js::now_ms);
        };
        let wakes = Wakes::new(short_idle).await;
        wakes.world.scan().await;
        let (wake, home) = (wakes.world.board.wake(), &wakes.world.home);
        for count in 1..=WAKES_PER_HOUR {
            let session = WakeSession {
                external_id: wakes.external_id.clone(),
                cwd: home.at("work"),
                cli_session_ids: vec![wakes.cli_session_id.clone()],
                permission_mode: "plan".into(),
                model: MODEL.into(),
            };
            let place = WakePlace { app_dir: home.at(".config/Claude"), config_dir: home.at(".claude") };
            let config = wake.config().await.unwrap().unwrap();
            assert_eq!(wake.wake(session, place, config).await.unwrap(), ResumeReply::Opened);
            let pid = wakes.run(count).await;
            wakes.until_ended(pid).await;
        }
        let limit = json!({ "error": format!("ASB woke this session {WAKES_PER_HOUR} times in the last hour.") });
        let start = Instant::now();
        assert_eq!(wakes.send("Made-up capped").await, (409, limit));
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        assert_eq!(wakes.runs().len(), WAKES_PER_HOUR);
        assert!(wakes.messages().is_empty());
        wakes.stop().await;
    });
}

/// 689, without the reason of the connector, which has its own tests
#[test]
fn without_the_wake_config_a_desktop_row_keeps_the_not_live_reason_and_text() {
    run(async {
        let wakes = Wakes::new(|home, _| home.remove("<home>/.config/asb/wake.json")).await;
        let row = wakes.row().await;
        assert_eq!(
            fields(&row, ["canWake", "canMessage", "messageReason", "canAttach"]),
            json!([null, false, "not-live", null])
        );
        let text = json!({ "error": "Open the session on the PC to send a message." });
        assert_eq!(wakes.send("Made-up text").await, (409, text));
        assert!(wakes.runs().is_empty());
        wakes.stop().await;
    });
}

/// The relay of the machine `b`, with its board as the binder. No request goes out.
async fn member_relay(wakes: &Wakes) -> StandIn {
    let binder: Rc<dyn TargetBinder> = Rc::new(wakes.world.board.clone());
    StandIn::new([B, A], wakes.world.clock.clock(), Some(binder), |_, _| ready(None)).await
}

/// The target of a request to the member.
fn target_of(row: &Value) -> Value {
    let Identity { source_id, scope_tag, kind, app_id, .. } = identity_of(row);
    json!({ "sourceId": source_id, "scopeTag": scope_tag, "type": kind.name(), "appId": app_id })
}

fn identity_of(row: &Value) -> Identity {
    let reference = row["reference"].as_str().unwrap();
    let parsed = asb_core::references::parse_reference(reference).unwrap();
    Identity {
        reference: reference.to_owned(),
        machine_id: parsed.machine_id().to_owned(),
        source_id: parsed.source_id().to_owned(),
        scope_tag: parsed.scope_tag().to_owned(),
        kind: parsed.kind(),
        app_id: parsed.app_id().to_owned(),
    }
}

/// `/peer/v2/resolve-session` of another machine.
async fn resolve(peer: &StandIn, row: &Value) -> Value {
    let reply = peer.relay.peer_resolve_exact(json!({ "api": 2, "target": target_of(row) }).into()).await;
    assert_eq!(reply.status, 200);
    reply.body.to_value()
}

/// The caller of the member routes: the certificate of the machine `a`.
fn caller() -> String {
    A.to_owned() + &"f".repeat(48)
}

/// `/peer/v2/deliver` of another machine: the reply without its message ID.
async fn deliver(peer: &StandIn, row: &Value, text: &str, remaining_ms: i64) -> Value {
    let message_id = random_uuid();
    let body = json!({ "api": 2, "target": target_of(row), "message": { "msgId": message_id, "text": text, "hopChain": [] },
        "remainingMs": remaining_ms, "sender": { "machineId": A, "sessionId": random_uuid(), "name": "made-up-codex", "mode": "prompting",
            "agent": "codex" } });
    let reply = peer.relay.peer_deliver_exact(body.into(), &caller()).await;
    let mut body = reply.body.to_value();
    assert_eq!(body.as_object_mut().unwrap().shift_remove("msgId"), Some(message_id.into()));
    body
}

/// 765
#[test]
fn another_machine_resolves_a_closed_desktop_row_that_asb_can_wake_as_ready_and_its_deliver_wakes_it_once() {
    run(async {
        let wakes = Wakes::new(|_, _| {}).await;
        let row = wakes.row().await;
        assert_eq!(fields(&row, ["canMessage", "messageReason"]), json!([true, null]));
        assert_eq!(wakes.world.exported().await[0].get("canWake"), None);
        let peer = member_relay(&wakes).await;
        let is_ready = json!({ "api": 2, "outcome": "ready" });
        assert_eq!(resolve(&peer, &row).await, is_ready);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(wakes.runs().is_empty() && wakes.owned().is_none());
        assert_eq!(
            deliver(&peer, &row, "Made-up member relay", 9_000).await,
            json!({ "api": 2, "outcome": "submitted" })
        );
        assert_eq!(wakes.runs().len(), 1);
        let writes = peer.writes();
        assert_eq!(writes.len(), 1);
        assert_eq!(
            [&writes[0]["binding"]["pid"], &writes[0]["message"]["text"]],
            [&json!(wakes.runs()[0]), &json!("Made-up member relay")]
        );
        assert_eq!(writes[0]["binding"].get("hostSessionId"), None);
        // While it runs, the resolve is ready through its live record.
        assert_eq!(resolve(&peer, &row).await, is_ready);
        peer.relay.stop().await;
        wakes.stop().await;
    });
}

/// 793
#[test]
fn a_member_deliver_with_too_little_time_for_the_wake_is_not_sent_binding_expired_never_unknown() {
    run(async {
        let wakes = Wakes::new(|_, _| {}).await;
        wakes.put("hold");
        let row = wakes.row().await;
        let peer = member_relay(&wakes).await;
        let expired = json!({ "api": 2, "outcome": "not-sent", "reason": "binding-expired" });
        // 100 ms before the margin of 5.5 s of the relay write: no process starts.
        assert_eq!(deliver(&peer, &row, "Made-up short", 6_100).await, expired);
        assert!(wakes.runs().is_empty());
        // About 1 s to wake, and this process does not listen yet: one start, and nothing is sent.
        let start = std::time::Instant::now();
        assert_eq!(deliver(&peer, &row, "Made-up late", 7_000).await, expired);
        assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
        assert_eq!(wakes.runs().len(), 1);
        assert!(peer.writes().is_empty());
        peer.relay.stop().await;
        wakes.stop().await;
    });
}

/// 815
#[test]
fn without_the_wake_config_another_machine_gets_not_live_from_the_resolve_and_the_deliver() {
    run(async {
        let wakes = Wakes::new(|home, _| home.remove("<home>/.config/asb/wake.json")).await;
        let row = wakes.row().await;
        assert_eq!(fields(&row, ["canMessage", "messageReason"]), json!([false, "not-live"]));
        let peer = member_relay(&wakes).await;
        assert_eq!(resolve(&peer, &row).await, json!({ "api": 2, "outcome": "unavailable", "reason": "not-live" }));
        let refused = json!({ "api": 2, "outcome": "not-sent", "reason": "not-live" });
        assert_eq!(deliver(&peer, &row, "Made-up text", 9_000).await, refused);
        assert!(wakes.runs().is_empty() && peer.writes().is_empty());
        peer.relay.stop().await;
        wakes.stop().await;
    });
}

/// The machine `a`, which has the rows of `wakes` as rows of a member and sends to its relay.
struct Sender {
    world: World,
    members: Members,
    relay: StandIn,
    row: Value,
}

impl Sender {
    /// `is_old`: the member has no v2 routes.
    async fn new(wakes: &Wakes, member: &Rc<StandIn>, is_old: bool) -> Self {
        let routes = member.clone();
        let relay = StandIn::new([A, B], wakes.world.clock.clock(), None, move |path, body| {
            let routes = routes.clone();
            Box::pin(async move {
                Some(match &*path {
                    "/peer/v1/peers" => PeerReply::new(200, json!({ "peers": [] })),
                    "/peer/v2/resolve-session" if !is_old => routes.relay.peer_resolve_exact(body).await,
                    "/peer/v2/deliver" if !is_old => routes.relay.peer_deliver_exact(body, &caller()).await,
                    _ => PeerReply::new(404, json!({ "error": "Not found." })),
                })
            })
        })
        .await;
        let board_relay: Rc<dyn BoardRelay> = Rc::new(relay.relay.clone());
        let (world, members) = World::with_members(&[("b", "test")], |home, options| {
            home.folder("<home>/.claude/sessions", 0o700);
            options.parts.relay = board_relay;
        })
        .await;
        let export = wakes.world.export().await;
        members.list("b", Some((export["rows"].as_array().unwrap(), json!({ "keys": export["keys"] }))));
        members.start(&world.board).await;
        let row = world.scan().await.remove(0);
        assert_eq!(row["remote"], true);
        Self { world, members, relay, row }
    }

    async fn open(&self, path: &str) -> Value {
        let body = json!({ "reference": self.row["reference"], "configDir": self.world.home.at(".claude") });
        self.world.post(path, &body).await.1
    }

    fn peers(&self) -> Vec<Value> {
        self.relay.relay.remote_peers().to_value()["peers"].as_array().unwrap().clone()
    }

    /// `POST /api/relay/send` of the relay program for a native message to the proxy row.
    async fn send(&self, session_id: &str, text: &str) -> (u16, Value) {
        let body = json!({ "machineId": B, "targetSessionId": session_id, "sender": { "machineId": A, "sessionId": random_uuid(),
            "name": "made-up-claude", "mode": "prompting", "agent": "claude" },
            "message": { "msgId": random_uuid(), "text": text, "hopChain": [] } });
        self.world.post("/api/relay/send", &body).await
    }

    async fn stop(self) {
        self.relay.relay.stop().await;
        self.members.group().stop().await;
        self.world.stop().await;
    }
}

const WRITTEN: fn() -> (u16, Value) = || (200, json!({ "ok": true, "outcome": "socket-written" }));

/// 869
#[test]
fn open_session_on_another_machine_gives_a_wake_ready_desktop_row_one_proxy_row_and_a_send_to_it_wakes_it_once() {
    run(async {
        let wakes = Wakes::new(|_, _| {}).await;
        wakes.row().await;
        let member = Rc::new(member_relay(&wakes).await);
        let sender = Sender::new(&wakes, &member, false).await;
        assert!(sender.peers().is_empty());
        let reply = sender.open("/api/agent/open-session").await;
        let note =
            "If the session is closed on test, ASB there starts it with no window for one turn when it gets a message.";
        assert_eq!(fields(&reply, ["location", "result", "notes"]), json!(["member", "opened", [note]]));
        let proxy = json!({ "machineId": B, "machineName": "test", "online": true, "sessionId": wakes.cli_session_id,
            "name": "Made-up wake task", "agent": "claude", "status": "idle", "remoteControl": false });
        assert_eq!(sender.peers(), [proxy]);
        // The relay program writes the record of the proxy row.
        let record =
            json!({ "sessionId": wakes.cli_session_id, "entrypoint": "asb-relay", "name": "test-made-up-wake-task" });
        sender.world.home.record(0, "<home>/.claude", &record, NOW);
        assert_eq!(sender.open("/api/agent/resolve-session").await["sendName"], "test-made-up-wake-task");
        // Only the resolve, which reads, went to the member.
        assert_eq!(sender.relay.requests(), ["/peer/v2/resolve-session"]);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(wakes.runs().is_empty() && wakes.owned().is_none());

        assert_eq!(sender.send(&wakes.cli_session_id, "Made-up on-demand text").await, WRITTEN());
        assert_eq!(wakes.runs().len(), 1);
        let writes = member.writes();
        assert_eq!(writes.len(), 1);
        assert_eq!(
            [&writes[0]["binding"]["pid"], &writes[0]["message"]["text"]],
            [&json!(wakes.runs()[0]), &json!("Made-up on-demand text")]
        );
        sender.stop().await;
        member.relay.stop().await;
        wakes.stop().await;
    });
}

/// 907
#[test]
fn open_session_on_another_machine_keeps_open_it_on_for_a_row_that_cannot_wake_and_for_an_older_member() {
    run(async {
        let wakes = Wakes::new(|_, _| {}).await;
        wakes.row().await;
        let member = Rc::new(member_relay(&wakes).await);
        for is_old in [true, false] {
            if !is_old {
                wakes.world.home.remove("<home>/.config/asb/wake.json");
            }
            let sender = Sender::new(&wakes, &member, is_old).await;
            let reply = sender.open("/api/agent/open-session").await;
            assert_eq!(fields(&reply, ["result", "message"]), json!(["refused", "Open it on test."]));
            assert!(sender.peers().is_empty());
            assert_eq!(sender.relay.requests(), ["/peer/v2/resolve-session"]);
            sender.stop().await;
        }
        assert!(wakes.runs().is_empty());
        member.relay.stop().await;
        wakes.stop().await;
    });
}

/// The last test of the file
#[test]
fn a_send_to_an_on_demand_row_whose_wake_is_too_slow_for_the_first_write_tries_once_more_and_the_text_arrives_once() {
    run(async {
        let wakes = Wakes::new(|_, _| {}).await;
        wakes.put("hold");
        wakes.row().await;
        let member = Rc::new(member_relay(&wakes).await);
        let sender = Sender::new(&wakes, &member, false).await;
        assert_eq!(sender.open("/api/agent/open-session").await["result"], "opened");
        // The program listens after the first try.
        let go_on = async {
            until("the second try", || sender.relay.requests().len() >= 4).await;
            assert!(member.writes().is_empty());
            wakes.world.home.remove("<home>/hold");
        };
        let (reply, ()) = tokio::join!(sender.send(&wakes.cli_session_id, "Made-up slow wake text"), go_on);
        assert_eq!(reply, WRITTEN());
        let (resolve, deliver) = ("/peer/v2/resolve-session", "/peer/v2/deliver");
        assert_eq!(sender.relay.requests(), [resolve, resolve, deliver, resolve, deliver]);
        assert_eq!(wakes.runs().len(), 1);
        assert_eq!(member.writes().len(), 1);
        assert_eq!(member.writes()[0]["message"]["text"], "Made-up slow wake text");
        sender.stop().await;
        member.relay.stop().await;
        wakes.stop().await;
    });
}
