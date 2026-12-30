//! The helper process of the OpenCode plugin: the receiver of one session, its inputs, and the questions for the phone.

use std::fs;

use asb_bridge::app_host::{App, AppRunConfig, run_app_host_io};
use asb_bridge::peer::{FrameKind, Inbox, hop_chain, inbox, peer_address, socket_path};
use asb_bridge::platform::process_start;
use asb_core::folder::read_dir_sorted;
use asb_core::js;
use asb_core::platform::Platform;
use asb_core::process::random_uuid;
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncWriteExt as _, DuplexStream};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, spawn_local};

use crate::support::{
    Frames, Reply, collect, env, fake_engine, make_dir, read_json, run, temporary, text, until, write,
};

const SESSION: &str = "ses_asbTestOpenCode01";
/// The row, the state file, and the drafts of the phone have this ID, so it may not change.
const BRIDGE_ID: &str = "18284f68-b2c6-5cca-8fb7-12d5973743f9";
const ENGINE_REQUEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// The folders of one user, and another agent that gets and sends frames.
struct Place {
    _folder: TempDir,
    root: String,
    peer_id: String,
    peer_inbox: Inbox,
    frames: Frames,
}

impl Place {
    async fn new() -> Self {
        let folder = temporary("asb-opencode-");
        let root = text(folder.path());
        for name in ["claude/sessions", "state", "s", "run", "plugin"] {
            make_dir(&format!("{root}/{name}"));
        }
        let config = json!({ "claudeConfigDir": format!("{root}/claude"), "stateDir": format!("{root}/state") });
        write(&format!("{root}/plugin/asb-bridge.json"), &config);
        let (pid, peer_id) = (std::os::unix::process::parent_id(), random_uuid());
        let frames = Frames::default();
        let peer_inbox = inbox(&format!("{root}/s"), collect(&frames), Some("peer.sock"), None).unwrap();
        let row = json!({
            "pid": pid, "sessionId": peer_id, "messagingSocketPath": socket_path(&peer_inbox.address).unwrap(), "cwd": root,
            "peerProtocol": 1, "startedAt": 1_700_000_000_000_i64, "procStart": process_start(pid).await.unwrap()
        });
        write(&format!("{root}/claude/sessions/{pid}.json"), &row);
        Self { _folder: folder, root, peer_id, peer_inbox, frames }
    }

    fn row(&self) -> Value {
        read_json(&format!("{}/claude/sessions/{}.json", self.root, std::process::id()))
    }

    fn database(&self) -> Connection {
        Connection::open(format!("{}/state/{BRIDGE_ID}.sqlite", self.root)).unwrap()
    }

    /// The status of a received message, when it is not open any more.
    async fn status_of(&self, id: &str) -> String {
        let database = self.database();
        until(|| {
            let query = "SELECT status FROM messages WHERE id=? AND status NOT IN ('pending','submitting')";
            database.query_row(query, [id], |row| row.get(0)).ok()
        })
        .await
    }

    /// A message of the other agent with this hop token; it gives the ID.
    async fn message(&self, token: &str) -> String {
        let id = random_uuid();
        let content = format!("<cross-session-message hop-chain=\"{token}\">\nhello {id}\n</cross-session-message>");
        let frame = json!({ "msgV": 1, "type": "user", "msg_id": id, "session_id": BRIDGE_ID,
            "from": peer_address(&socket_path(&self.peer_inbox.address).unwrap()),
            "message": { "role": "user", "content": content } });
        let mut stream = UnixStream::connect(self.row()["messagingSocketPath"].as_str().unwrap()).await.unwrap();
        stream.write_all(format!("{}\n", js::stringify(&frame)).as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
        id
    }

    /// The hop tokens of the messages that the other agent got, without the last token, which is the one of the sender.
    fn hops_received(&self) -> Vec<Vec<String>> {
        let frames = self.frames.borrow();
        let messages = frames.iter().filter(|frame| frame.kind == FrameKind::User);
        messages
            .map(|frame| {
                let mut hops = hop_chain(&frame.content().unwrap().to_string_lossy());
                hops.pop();
                hops
            })
            .collect()
    }

    /// The hop tokens of the next message of the helper.
    async fn hops_of_a_send(&self, helper: &mut Helper) -> Vec<String> {
        let before = self.hops_received().len();
        let (is_sent, result) =
            helper.call("send_message", json!({ "sessionId": self.peer_id, "text": "an answer" })).await;
        assert!(is_sent, "{result}");
        until(|| self.hops_received().get(before).cloned()).await
    }
}

/// The helper with the test in the place of the plugin.
struct Helper {
    input: DuplexStream,
    output: mpsc::UnboundedReceiver<String>,
    task: JoinHandle<std::io::Result<i32>>,
}

impl Helper {
    async fn start(place: &Place) -> Self {
        let root = &place.root;
        let config = AppRunConfig {
            app: App::Opencode,
            folder: format!("{root}/plugin"),
            env: env(&[("HOME", root), ("XDG_RUNTIME_DIR", &format!("{root}/run"))]),
            home: root.clone(),
            platform: Platform::Linux,
            pid: std::process::id(),
            answer_wait: None,
            handle_signals: false,
        };
        let (input, reader) = tokio::io::duplex(64 * 1024);
        let (sender, output) = mpsc::unbounded_channel();
        let write = std::rc::Rc::new(move |line: &str| drop(sender.send(line.to_owned())));
        let task = spawn_local(run_app_host_io(config, reader, write, None));
        let mut helper = Self { input, output, task };
        helper.send(json!({ "t": "hello", "sessionId": SESSION, "cwd": root, "title": "Demo" })).await;
        assert_eq!(helper.next("status").await["reason"], "");
        helper
    }

    async fn send(&mut self, message: Value) {
        self.input.write_all(format!("{}\n", js::stringify(&message)).as_bytes()).await.unwrap();
    }

    /// The next message of this kind.
    async fn next(&mut self, kind: &str) -> Value {
        loop {
            let message = js::parse(&self.output.recv().await.expect("the helper ended")).unwrap();
            if message["t"] == kind {
                return message;
            }
        }
    }

    async fn call(&mut self, tool: &str, args: Value) -> (bool, String) {
        self.send(json!({ "t": "call", "id": tool, "tool": tool, "args": args })).await;
        let result = self.next("result").await;
        assert_eq!(result["id"], tool);
        (result["ok"] == true, result["text"].as_str().unwrap().to_owned())
    }

    async fn stop(mut self) {
        self.send(json!({ "t": "shutdown" })).await;
        assert_eq!(self.task.await.unwrap().unwrap(), 0);
    }
}

#[test]
fn an_opencode_session_has_its_own_row_name_and_status_and_a_new_title_renames_the_row() {
    run(async {
        let place = Place::new().await;
        let mut helper = Helper::start(&place).await;
        let row = place.row();
        assert_eq!([&row["sessionId"], &row["opencodeSessionId"]], [BRIDGE_ID, SESSION]);
        assert_eq!(row["entrypoint"], "opencode-asb-bridge");
        assert!(row["name"].as_str().unwrap().starts_with("opencode-demo-"), "{row}");

        helper.send(json!({ "t": "state", "state": "working", "mode": "bypass", "title": "Other name" })).await;
        let (_, status) = helper.call("status", json!({})).await;
        let status = js::parse(&status).unwrap();
        assert_eq!([&status["openCodeSessionId"], &status["threadId"]], [SESSION, BRIDGE_ID]);
        assert_eq!([&status["runtime"]["status"], &status["runtime"]["mode"]], ["busy", "bypass"]);
        assert!(place.row()["name"].as_str().unwrap().starts_with("opencode-other-name-"));
        helper.stop().await;
        // No file of the receiver stays; the other row is the one of the made-up agent.
        assert_eq!(read_dir_sorted(format!("{}/claude/sessions", place.root)).unwrap().len(), 1);
        place.peer_inbox.close().await.unwrap();
    });
}

#[test]
fn an_answer_carries_the_hops_of_the_message_after_a_restart_too_and_a_human_input_ends_them() {
    run(async {
        let place = Place::new().await;
        // With no known origin, a send could go around between two agents without an end.
        let mut helper = Helper::start(&place).await;
        let (is_sent, reason) = helper.call("send_message", json!({ "sessionId": place.peer_id, "text": "x" })).await;
        assert!(!is_sent && reason.contains("origin"), "{reason}");

        let token = "a".repeat(24);
        place.message(&token).await;
        let deliver = helper.next("deliver").await;
        assert_eq!(deliver["kind"], "peer");
        helper.send(json!({ "t": "delivered", "id": deliver["id"], "nativeId": "msg_one" })).await;
        assert_eq!(place.hops_of_a_send(&mut helper).await, [&*token]);
        helper.stop().await;

        // The context of the session names the input by the ID of OpenCode.
        let mut helper = Helper::start(&place).await;
        helper.send(json!({ "t": "human", "id": "msg_one" })).await;
        assert_eq!(place.hops_of_a_send(&mut helper).await, [&*token]);
        helper.send(json!({ "t": "human", "id": "msg_two" })).await;
        assert_eq!(place.hops_of_a_send(&mut helper).await, [""; 0]);
        helper.stop().await;
        place.peer_inbox.close().await.unwrap();
    });
}

/// `failed` can be a message that is in the session, so nobody may send it again; `refused` proves that it is not.
#[test]
fn an_error_of_opencode_gives_unknown_and_a_refusal_drops_the_message_with_a_receipt() {
    run(async {
        let place = Place::new().await;
        let mut helper = Helper::start(&place).await;
        for (answer, status) in [("failed", "unknown"), ("refused", "dropped")] {
            let id = place.message(&"b".repeat(24)).await;
            let deliver = helper.next("deliver").await;
            helper.send(json!({ "t": answer, "id": deliver["id"], "reason": "no prompt" })).await;
            assert_eq!(place.status_of(&id).await, status);
        }
        until(|| (!place.frames.borrow().is_empty()).then_some(())).await;
        assert_eq!(place.frames.borrow().len(), 1);
        assert_eq!(place.frames.borrow()[0].text("status").as_deref(), Some("dropped"));
        helper.stop().await;
        place.peer_inbox.close().await.unwrap();
    });
}

#[test]
fn the_open_requests_are_in_the_state_file_until_the_end() {
    run(async {
        let place = Place::new().await;
        let mut helper = Helper::start(&place).await;
        let waits = || {
            let query = "SELECT approvals,questions,approval_at,question_at FROM runtime";
            let row = place.database().query_row(query, [], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get(2)?, row.get(3)?))
            });
            row.unwrap()
        };
        // The time of a kind with no open request does not count.
        let message = json!({ "t": "waits", "approvals": 2, "questions": 0, "approvalAt": 7, "questionAt": 8 });
        helper.send(message).await;
        until(|| (waits() == (2, 0, Some(7_i64), None::<i64>)).then_some(())).await;
        helper.stop().await;
        assert_eq!(waits(), (0, 0, None, None));
        place.peer_inbox.close().await.unwrap();
    });
}

#[test]
fn the_phone_gets_a_card_with_no_hidden_character_and_a_cancel_ends_its_wait() {
    run(async {
        let place = Place::new().await;
        let decided = json!({ "state": "answered", "decision": "deny", "note": "Not now." });
        let answers = json!({ "state": "answered", "answerItems": [{ "selected": ["Red"], "other": "Blue" }] });
        let polls = std::cell::RefCell::new(vec![Reply::Never, Reply::Json(answers), Reply::Json(decided)]);
        let engine = fake_engine(&format!("{}/run", place.root), move |call| match &*call.route {
            "/api/agent/wait" => Reply::Json(json!({ "wait": true, "requestId": ENGINE_REQUEST })),
            _ => polls.borrow_mut().pop().unwrap(),
        })
        .await;
        let mut helper = Helper::start(&place).await;
        assert_eq!(helper.call("phone_check", json!({})).await, (true, "true".into()));

        let card = |command: &str| {
            json!({ "kind": "tool", "title": "Allow a shell command?", "note": true,
                "display": [{ "label": "Command", "text": command, "mono": true }] })
        };
        let (_, decision) = helper.call("phone_approval", card("touch a\u{202e}.txt")).await;
        assert_eq!(js::parse(&decision).unwrap(), json!({ "decision": "deny", "note": "Not now." }));
        let questions = json!([{ "question": "Which one?", "options": [{ "label": "Red" }], "multiSelect": true }]);
        let (_, answer) = helper.call("phone_question", questions.clone()).await;
        assert_eq!(js::parse(&answer).unwrap(), json!([{ "selected": ["Red"], "other": "Blue" }]));

        let bodies: Vec<Value> = engine.calls.borrow().iter().map(|call| call.json()).collect();
        let asked = |request: Value| {
            let mut body = json!({ "provider": "opencode", "sessionKey": SESSION });
            body.as_object_mut().unwrap().extend(request.as_object().unwrap().clone());
            body
        };
        assert_eq!(bodies[0], asked(json!({ "checkApproval": true })));
        assert_eq!(bodies[1], asked(json!({ "approval": card("touch a.txt") })));
        assert_eq!(bodies[3], asked(json!({ "question": { "questions": questions } })));

        // The engine holds this poll open.
        helper.send(json!({ "t": "call", "id": "open", "tool": "phone_approval", "args": card("ls") })).await;
        until(|| (engine.calls.borrow().len() == 7).then_some(())).await;
        helper.send(json!({ "t": "cancel", "id": "open" })).await;
        assert_eq!(helper.next("result").await["text"], "null");
        helper.stop().await;
        place.peer_inbox.close().await.unwrap();
    });
}

/// The state file that the plugin of Bridge 0.16.0 wrote with its own Bridge in TypeScript.
#[test]
fn a_state_file_of_the_old_plugin_keeps_its_messages() {
    run(async {
        let place = Place::new().await;
        let token = "c".repeat(24);
        let old = place.database();
        old.execute_batch(&format!(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE receiver (singleton INTEGER PRIMARY KEY CHECK(singleton=1), pid INTEGER NOT NULL, proc_start TEXT NOT NULL);
             CREATE TABLE lifecycle (singleton INTEGER PRIMARY KEY CHECK(singleton=1), generation TEXT NOT NULL, active INTEGER NOT NULL, ended_at INTEGER);
             CREATE TABLE runtime (singleton INTEGER PRIMARY KEY CHECK(singleton=1), status TEXT NOT NULL, mode TEXT NOT NULL,
               updated_at INTEGER, hop_token TEXT, approvals INTEGER NOT NULL DEFAULT 0, questions INTEGER NOT NULL DEFAULT 0,
               approval_at INTEGER, question_at INTEGER);
             CREATE TABLE inbound_policy (singleton INTEGER PRIMARY KEY CHECK(singleton=1), policy TEXT NOT NULL);
             CREATE TABLE idle_requests (id TEXT PRIMARY KEY, peer_id TEXT NOT NULL, peer_address TEXT NOT NULL, peer_start TEXT,
               direction TEXT NOT NULL, status TEXT NOT NULL, expires_at INTEGER NOT NULL, UNIQUE(direction,peer_address));
             CREATE TABLE messages (id TEXT PRIMARY KEY, peer_id TEXT NOT NULL, direction TEXT NOT NULL, text TEXT NOT NULL,
               status TEXT NOT NULL, turn_id TEXT, created_at INTEGER NOT NULL DEFAULT (unixepoch()), peer_address TEXT, peer_start TEXT,
               from_mode TEXT, expires_at INTEGER, kind TEXT NOT NULL DEFAULT 'message', drop_reason TEXT, status_reason TEXT,
               awaiting_input INTEGER NOT NULL DEFAULT 0, released_from_hold INTEGER NOT NULL DEFAULT 0, native_input_id TEXT,
               phone_input INTEGER NOT NULL DEFAULT 0, desktop_input_id TEXT);
             CREATE TABLE peer_guard (sender TEXT PRIMARY KEY, tokens REAL NOT NULL, updated_at INTEGER NOT NULL, body TEXT NOT NULL, body_at INTEGER NOT NULL);
             INSERT INTO runtime (singleton,status,mode) VALUES (1,'idle','prompting');
             INSERT INTO inbound_policy VALUES (1,'default');
             INSERT INTO messages (id,peer_id,direction,text,status,native_input_id) VALUES ('old','{BRIDGE_ID}','in',
               '<cross-session-message hop-chain=\"{token}\">\nhello\n</cross-session-message>','started','msg_old');"
        ))
        .unwrap();
        drop(old);
        let mut helper = Helper::start(&place).await;
        helper.send(json!({ "t": "human", "id": "msg_old" })).await;
        assert_eq!(place.hops_of_a_send(&mut helper).await, [&*token]);
        let (_, status) = helper.call("status", json!({})).await;
        let status = js::parse(&status).unwrap();
        let ids: Vec<&Value> = status["messages"].as_array().unwrap().iter().map(|message| &message["id"]).collect();
        assert!(ids.len() == 2 && ids.contains(&&json!("old")), "{status}");
        helper.stop().await;
        let mode =
            asb_core::safe_file::mode(&fs::metadata(format!("{}/state/{BRIDGE_ID}.sqlite", place.root)).unwrap());
        assert_eq!(mode & 0o777, 0o600);
        place.peer_inbox.close().await.unwrap();
    });
}
