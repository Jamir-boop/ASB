//! Step 2 cross-implementation oracles against the real baseline 1.26.0 `Bridge` under Bun:
//! 1. Two-way comparison across 1,000 seeded sequences x 2 seeds (0 differences).
//! 2. Mixed pairs over real Unix sockets (TypeScript -> Rust and Rust -> TypeScript).
//! 3. Shared SQLite database alternating TypeScript and Rust `Bridge` instances.
//!
//! Run with:
//! `ASB_BASELINE=/path/to/baseline-1.26 rcargo test --offline -p asb-bridge --test baseline bridge_oracle -- --ignored`

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::rc::Rc;

use asb_bridge::bridge::{Bridge, Policy, Waits};
use asb_bridge::delivery::DeliveryRefused;
use asb_bridge::host::{
    Delivered, Delivery, DeliveryError, Host, Input, Inputs, LatestInput, LocalFuture, Runtime, Target, WithdrawnInput,
};
use asb_bridge::peer::{MAX_LINE_LENGTH, SendError, inbox, peers, socket_path};
use asb_bridge::platform::{outbox_path, process_start};
use asb_core::js::{self, Units};
use asb_core::platform::Platform;
use asb_core::process::{random_uuid, start_with};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::support::{Frames, Reply, collect, env, fake_engine, make_dir, run, temporary, text, until, write};

/// Deterministic PRNG (mulberry32, matching wire.rs).
struct Rng(u32);

impl Rng {
    fn next_u32(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        t ^ (t >> 14)
    }

    fn below(&mut self, max: usize) -> usize {
        (self.next_u32() as usize) % max
    }

    fn uuid(&mut self) -> String {
        let a = self.next_u32();
        let b = (self.next_u32() & 0xffff_0fff) | 0x0000_4000;
        let c = (self.next_u32() & 0x3fff_ffff) | 0x8000_0000;
        let d = self.next_u32();
        format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:04x}{:08x}",
            a,
            (b >> 16) & 0xffff,
            b & 0xffff,
            (c >> 16) & 0xffff,
            c & 0xffff,
            d
        )
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Client handle to `tests/fixtures/bridge-core-peer.mjs`.
struct TsWorker {
    _child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    stderr_path: String,
    pid: u32,
}

impl TsWorker {
    async fn start(root: &str) -> Self {
        assert!(std::env::var_os("ASB_BASELINE").is_some(), "set ASB_BASELINE");
        let stderr_path = format!("{root}/ts.stderr");
        let stderr_file = File::create(&stderr_path).unwrap();
        let mut cmd = Command::new("bun");
        cmd.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bridge-core-peer.mjs"))
            .env("HOME", root)
            .env("CODEX_HOME", format!("{root}/.codex"))
            .env("XDG_STATE_HOME", format!("{root}/xdg-state"))
            .env("XDG_RUNTIME_DIR", format!("{root}/xdg-run"))
            .env("CLAUDE_CONFIG_DIR", format!("{root}/xdg-claude"))
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_file));
        let mut child = start_with(&mut cmd, Command::as_std_mut, Command::spawn).unwrap();
        let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let mut worker = Self { _child: child, stdin, stdout: BufReader::new(stdout).lines(), stderr_path, pid: 0 };
        let line = worker.stdout.next_line().await.unwrap().expect("bun worker exited on startup");
        let ready: Value = serde_json::from_str(&line).unwrap();
        worker.pid = ready["pid"].as_u64().unwrap() as u32;
        worker
    }

    async fn call(&mut self, command: &str, mut args: Value) -> Value {
        args.as_object_mut().unwrap().insert("command".into(), json!(command));
        let line = js::stringify(&args) + "\n";
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        let reply = self.stdout.next_line().await.unwrap().expect("bun worker exited unexpectedly");
        serde_json::from_str(&reply).unwrap()
    }

    async fn ok(&mut self, command: &str, args: Value) -> Value {
        let reply = self.call(command, args).await;
        assert_eq!(reply["ok"], true, "{command} failed in TS: {reply}");
        reply["value"].clone()
    }

    async fn spawn_cmd(&mut self, tag: &str, inner: &str, args: Value) {
        self.ok("spawn", json!({ "tag": tag, "inner": inner, "args": args })).await;
    }

    async fn await_cmd(&mut self, tag: &str) -> Value {
        self.call("await", json!({ "tag": tag })).await
    }

    fn stderr_text(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    async fn exit(mut self) {
        let _ = self.call("exit", json!({})).await;
    }
}

/// Scriptable Rust host mirroring `makeHost` in `bridge-core-peer.mjs`.
#[derive(Clone)]
enum DeliverMode {
    Ok(String, Option<String>),
    Refused(String),
    Failed(String),
}

struct OracleHostState {
    entrypoint: &'static str,
    transport: String,
    remote_agent: &'static str,
    pid: u32,
    runtime: Runtime,
    runtime_err: Option<String>,
    inputs: Inputs,
    inputs_err: Option<String>,
    inputs_delay_ms: u64,
    deliver: DeliverMode,
    agy_checkpoint: Option<Option<i64>>,
    submissions: Vec<Value>,
}

struct OracleHost(RefCell<OracleHostState>);

impl OracleHost {
    fn new(entrypoint: &'static str, transport: &str, remote_agent: &'static str) -> Rc<Self> {
        Rc::new(Self(RefCell::new(OracleHostState {
            entrypoint,
            transport: transport.into(),
            remote_agent,
            pid: std::process::id(),
            runtime: Runtime::new("idle", "prompting"),
            runtime_err: None,
            inputs: Inputs { latest: LatestInput::None, consumed: Vec::new(), lost: Vec::new(), withdrawn: Vec::new() },
            inputs_err: None,
            inputs_delay_ms: 0,
            deliver: DeliverMode::Ok("started".into(), None),
            agy_checkpoint: None,
            submissions: Vec::new(),
        })))
    }

    fn drain_submissions(&self) -> Vec<Value> {
        std::mem::take(&mut self.0.borrow_mut().submissions)
    }
}

impl Host for OracleHost {
    fn entrypoint(&self) -> &'static str {
        self.0.borrow().entrypoint
    }

    fn transport(&self) -> io::Result<String> {
        Ok(self.0.borrow().transport.clone())
    }

    fn remote_agent(&self) -> &'static str {
        self.0.borrow().remote_agent
    }

    fn pid(&self) -> u32 {
        self.0.borrow().pid
    }

    fn receiver_error(&self) -> &'static str {
        asb_bridge::host::CODEX_RECEIVER_ERROR
    }

    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
        let res = {
            let state = self.0.borrow();
            match &state.runtime_err {
                Some(err) => Err(io::Error::other(err.clone())),
                None => Ok(state.runtime.clone()),
            }
        };
        Box::pin(async move { res })
    }

    fn inputs(&self, _: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>> {
        let (delay_ms, res) = {
            let state = self.0.borrow();
            let res = match &state.inputs_err {
                Some(err) => Err(io::Error::other(err.clone())),
                None => Ok(state.inputs.clone()),
            };
            (state.inputs_delay_ms, res)
        };
        Box::pin(async move {
            if delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            res
        })
    }

    fn deliver(&self, delivery: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>> {
        let outcome = {
            let mut state = self.0.borrow_mut();
            let agy_expires_at = delivery.agy_queue.as_ref().and_then(|q| q.expires_at);
            if let Some(cp) = state.agy_checkpoint
                && let Some(queue) = &delivery.agy_queue
            {
                let _ = (queue.checkpoint)(cp);
            }
            let mode = state.deliver.clone();
            match mode {
                DeliverMode::Ok(status, turn_id) => {
                    state.submissions.push(json!({
                        "inputId": delivery.input_id,
                        "text": delivery.text.to_string_lossy(),
                        "namedMessage": delivery.named_message,
                        "phone": delivery.phone,
                        "agyExpiresAt": agy_expires_at,
                    }));
                    Ok(Delivered { status, turn_id })
                }
                DeliverMode::Refused(msg) => Err(DeliveryError::Refused(DeliveryRefused(msg))),
                DeliverMode::Failed(msg) => {
                    state.submissions.push(json!({
                        "inputId": delivery.input_id,
                        "text": delivery.text.to_string_lossy(),
                        "namedMessage": delivery.named_message,
                        "phone": delivery.phone,
                        "agyExpiresAt": agy_expires_at,
                    }));
                    Err(DeliveryError::Failed(io::Error::other(msg)))
                }
            }
        };
        Box::pin(async move { outcome })
    }
}

fn sqlite_val(v: rusqlite::types::Value) -> Value {
    match v {
        rusqlite::types::Value::Null => Value::Null,
        rusqlite::types::Value::Integer(n) => json!(n),
        rusqlite::types::Value::Real(f) => json!(f),
        rusqlite::types::Value::Text(s) => Value::String(s),
        rusqlite::types::Value::Blob(b) => json!(b),
    }
}

fn read_all_tables(db_path: &str) -> BTreeMap<String, Vec<Map<String, Value>>> {
    let db = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut out = BTreeMap::new();
    for table in ["idle_requests", "inbound_policy", "lifecycle", "messages", "peer_guard", "receiver", "runtime"] {
        let mut info = db.prepare(&format!("PRAGMA table_info({table})")).unwrap();
        let cols: Vec<String> = info.query_map([], |r| r.get(1)).unwrap().collect::<Result<_, _>>().unwrap();
        let order = match table {
            "messages" | "idle_requests" => "rowid",
            "peer_guard" => "sender",
            _ => "singleton",
        };
        let mut stmt = db.prepare(&format!("SELECT * FROM {table} ORDER BY {order}")).unwrap();
        let rows: Vec<Map<String, Value>> = stmt
            .query_map([], |row| {
                let mut m = Map::new();
                for (i, c) in cols.iter().enumerate() {
                    m.insert(c.clone(), sqlite_val(row.get(i)?));
                }
                Ok(m)
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        out.insert(table.to_owned(), rows);
    }
    out
}

/// Deterministic per-side canonicalizer for random UUIDs, hop tokens, paths, and wall-clock timestamps.
struct Normalizer {
    fixed_uuids: Vec<String>,
    uuid_map: BTreeMap<String, String>,
    own_hop: Option<String>,
    replacements: Vec<(String, String)>,
}

impl Normalizer {
    fn new(fixed_uuids: Vec<String>, replacements: Vec<(String, String)>) -> Self {
        Self { fixed_uuids, uuid_map: BTreeMap::new(), own_hop: None, replacements }
    }

    fn set_own_hop(&mut self, hop: Option<String>) {
        self.own_hop = hop;
    }

    fn norm_str(&mut self, input: &str) -> String {
        let mut s = input.to_owned();
        for (from, to) in &self.replacements {
            if !from.is_empty() {
                s = s.replace(from, to);
            }
        }
        if let Some(hop) = &self.own_hop
            && !hop.is_empty()
        {
            s = s.replace(hop, "<own-hop>");
        }
        // Replace any non-fixed UUIDs in order of first appearance.
        let bytes = s.as_bytes();
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        while i < bytes.len() {
            if i + 36 <= bytes.len() && is_uuid_bytes(&bytes[i..i + 36]) {
                let candidate = &s[i..i + 36];
                if self.fixed_uuids.iter().any(|u| u == candidate) {
                    out.push_str(candidate);
                } else {
                    let next_idx = self.uuid_map.len();
                    let label = self
                        .uuid_map
                        .entry(candidate.to_owned())
                        .or_insert_with(|| format!("<uuid-{next_idx}>"))
                        .clone();
                    out.push_str(&label);
                }
                i += 36;
            } else {
                let ch = s[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        out
    }

    fn norm_value(&mut self, value: &Value) -> Value {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
            Value::String(s) => Value::String(self.norm_str(s)),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.norm_value(v)).collect()),
            Value::Object(map) => {
                let mut out = Map::new();
                for (k, v) in map {
                    if matches!(
                        k.as_str(),
                        "created_at"
                            | "updated_at"
                            | "ended_at"
                            | "expires_at"
                            | "finished_at"
                            | "finishedAt"
                            | "recent_at"
                            | "body_at"
                            | "window_start"
                            | "approval_at"
                            | "question_at"
                            | "agyExpiresAt"
                            | "startedAt"
                            | "updatedAt"
                            | "statusUpdatedAt"
                            | "waitingApprovalAt"
                            | "waitingQuestionAt"
                    ) {
                        out.insert(k.clone(), if v.is_null() { Value::Null } else { json!("<ts>") });
                    } else if k == "pid" {
                        out.insert(k.clone(), if v.is_null() { Value::Null } else { json!("<pid>") });
                    } else if k == "proc_start" || k == "procStart" {
                        out.insert(k.clone(), if v.is_null() { Value::Null } else { json!("<proc-start>") });
                    } else if k == "hop_token" {
                        out.insert(k.clone(), if v.is_null() { Value::Null } else { json!("<own-hop>") });
                    } else if k == "tokens" {
                        out.insert(k.clone(), v.as_f64().map_or_else(|| v.clone(), |n| json!(n.floor() as i64)));
                    } else {
                        out.insert(k.clone(), self.norm_value(v));
                    }
                }
                Value::Object(out)
            }
        }
    }
}

fn same(a: &Value, b: &Value, what: &str) {
    assert_eq!(js::stringify(a), js::stringify(b), "{what}");
}

fn read_registry_row(cfg_dir: &str, pid: u32) -> Value {
    let path = format!("{cfg_dir}/sessions/{pid}.json");
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("missing registry row {path}: {e}"));
    js::parse(&raw).unwrap_or_else(|e| panic!("invalid JSON in {path}: {e}"))
}

fn is_uuid_bytes(b: &[u8]) -> bool {
    if b.len() != 36 {
        return false;
    }
    for (idx, &ch) in b.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

async fn send_raw_frame(inbox_addr: &str, frame: &Value) {
    let p = socket_path(inbox_addr).unwrap();
    let mut s = UnixStream::connect(&p).await.unwrap();
    let line = js::stringify(frame) + "\n";
    s.write_all(line.as_bytes()).await.unwrap();
    s.shutdown().await.unwrap();
}

async fn post_outbox_json(inbox_addr: &str, req: &Value) -> Value {
    let out_sock = outbox_path(&socket_path(inbox_addr).unwrap(), Platform::CURRENT).unwrap();
    let mut s = UnixStream::connect(&out_sock).await.unwrap();
    s.write_all((js::stringify(req) + "\n").as_bytes()).await.unwrap();
    let mut buf = String::new();
    s.read_to_string(&mut buf).await.unwrap();
    js::parse(buf.lines().next().unwrap()).unwrap()
}

fn norm_result(res: Result<asb_bridge::bridge::SendResult, SendError>) -> Value {
    match res {
        Ok(val) => json!({
            "ok": true,
            "value": { "messageId": val.message_id, "subscriptionId": val.subscription_id, "status": val.status }
        }),
        Err(SendError::Refused(refused)) => json!({ "ok": false, "error": refused.message, "refused": true }),
        Err(SendError::Failed(err)) => json!({ "ok": false, "error": err.to_string(), "refused": false }),
    }
}

fn norm_frames(frames: &Frames, norm: &mut Normalizer) -> Value {
    let list: Vec<Value> = frames.borrow_mut().drain(..).map(|fr| norm.norm_value(&fr.value().to_value())).collect();
    Value::Array(list)
}

async fn run_one_sequence(worker: &mut TsWorker, base_root: &str, seed: u32, seq_idx: usize) {
    let mut rng = Rng(seed.wrapping_mul(2654435761).wrapping_add(seq_idx as u32 + 1));
    let seq_dir = format!("{base_root}/s{seq_idx}");
    let rust_root = format!("{seq_dir}/r");
    let ts_root = format!("{seq_dir}/t");
    for side in [&rust_root, &ts_root] {
        make_dir(&format!("{side}/cfg/sessions"));
        make_dir(&format!("{side}/st"));
        make_dir(&format!("{side}/sock"));
        make_dir(&format!("{side}/work"));
        make_dir(&format!("{side}/run"));
    }

    let (transport, entrypoint) = *rng.pick(&[
        ("desktop", "codex-asb-bridge"),
        ("app-server", "codex-asb-bridge"),
        ("agy", "agy-asb-bridge"),
        ("mcode", "mcode-asb-bridge"),
    ]);

    let thread_id = rng.uuid();
    let peer_id = rng.uuid();
    let phone_id = rng.uuid();
    let remote_id = rng.uuid();
    let member_ref = format!("asb:1/{}/codex/{}/codex:{}", "b".repeat(16), "cd".repeat(16), rng.uuid());
    let local_ref = format!("asb:1/{}/claude-desktop-code/{}/claude-cli:{peer_id}", "a".repeat(16), "ab".repeat(16));
    let peer_pid = std::os::unix::process::parent_id();
    let peer_start = process_start(peer_pid).await.unwrap();

    // Two identical peer inboxes (one for Rust Bridge, one for TS Bridge) so they never interfere.
    let rust_frames = Frames::default();
    let ts_frames = Frames::default();
    let rust_peer_inbox =
        inbox(&format!("{rust_root}/sock"), collect(&rust_frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
    let ts_peer_inbox =
        inbox(&format!("{ts_root}/sock"), collect(&ts_frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
    let rust_peer_path = socket_path(&rust_peer_inbox.address).unwrap();
    let ts_peer_path = socket_path(&ts_peer_inbox.address).unwrap();

    let peer_features = if rng.below(5) == 0 { json!([]) } else { json!(["notify_idle"]) };
    let peer_name = *rng.pick(&["peer-alpha", "Fix board rows", "evil, sessionId z", ""]);
    let write_peer_row = |cfg: &str, ppath: &str, sid: &str, name: &str| {
        let mut row = json!({
            "pid": peer_pid, "sessionId": sid, "messagingSocketPath": ppath, "cwd": cfg,
            "peerProtocol": 1, "peerFeatures": peer_features, "startedAt": 1700000000000i64,
            "entrypoint": "cli", "procStart": peer_start
        });
        if !name.is_empty() {
            row["name"] = json!(name);
        }
        write(&format!("{cfg}/sessions/{peer_pid}.json"), &row);
    };
    write_peer_row(&format!("{rust_root}/cfg"), &rust_peer_path, &peer_id, peer_name);
    write_peer_row(&format!("{ts_root}/cfg"), &ts_peer_path, &peer_id, peer_name);

    // Shared fake engine configuration (independent per side so pid in resolve-bound/send-member matches each side's runtime pid).
    let remote_reply_mode = Rc::new(RefCell::new("ok".to_owned()));
    let resolve_mode = Rc::new(RefCell::new("local".to_owned()));
    let member_mode = Rc::new(RefCell::new("submitted".to_owned()));

    let make_side_engine = |run_dir: String,
                            cfg_dir: String,
                            ppath: String,
                            pstart: String,
                            pid_for_engine: u32,
                            tid: String,
                            pid_peer: String,
                            rid: String| {
        let r_mode = Rc::clone(&remote_reply_mode);
        let res_mode = Rc::clone(&resolve_mode);
        let mem_mode = Rc::clone(&member_mode);
        async move {
            let home = text(fs::canonicalize(format!("{cfg_dir}/sessions")).unwrap());
            let remote = json!({
                "machineId": "b".repeat(16), "machineName": "beta", "online": true,
                "sessionId": rid, "name": "codex-task", "agent": "codex", "status": "idle", "remoteControl": false
            });
            fake_engine(&run_dir, move |call| match call.route.as_str() {
                "/api/relay/remote-peers" => match r_mode.borrow().as_str() {
                    "list-500" => Reply::Status(500),
                    "two-machines" => {
                        let mut gamma = remote.clone();
                        gamma["machineId"] = json!("c".repeat(16));
                        gamma["machineName"] = json!("gamma");
                        Reply::Json(json!({ "peers": [remote, gamma] }))
                    }
                    _ => Reply::Json(json!({ "peers": [remote] })),
                },
                "/api/relay/homes" => Reply::Json(json!({ "machineId": "a".repeat(16), "machineName": "alpha", "homes": [] })),
                "/api/relay/send" => match r_mode.borrow().as_str() {
                    "ok" => Reply::Json(json!({ "ok": true, "outcome": "socket-written" })),
                    "machine-offline" | "too-large" | "rate-limited" | "refused" | "unknown" | "target-unavailable" => {
                        Reply::Json(json!({ "ok": false, "reason": r_mode.borrow().as_str() }))
                    }
                    _ => Reply::Status(500),
                },
                "/api/agent/resolve-bound" => {
                    let msg_id = call.json()["msgId"].as_str().unwrap().to_owned();
                    let make_b = |exp_delta: i64, rsid: &str| {
                        json!({
                            "registryHome": home, "runtimeSessionId": rsid, "pid": peer_pid,
                            "procStart": pstart, "messagingSocketPath": ppath, "msgId": msg_id,
                            "expiresAtMs": js::now_ms() + exp_delta
                        })
                    };
                    match res_mode.borrow().as_str() {
                        "local" => Reply::Json(json!({ "apiVersion": 1, "ok": true, "pid": pid_for_engine, "binding": make_b(10_000, &pid_peer) })),
                        "late" => Reply::Late(25, json!({ "apiVersion": 1, "ok": true, "pid": pid_for_engine, "binding": make_b(10_000, &pid_peer) })),
                        "wrong-pid" => Reply::Json(json!({ "apiVersion": 1, "ok": true, "pid": pid_for_engine + 1, "binding": make_b(10_000, &pid_peer) })),
                        "expired" => Reply::Json(json!({ "apiVersion": 1, "ok": true, "pid": pid_for_engine, "binding": make_b(-10, &pid_peer) })),
                        "self" => Reply::Json(json!({ "apiVersion": 1, "ok": true, "pid": pid_for_engine, "binding": make_b(10_000, &tid) })),
                        "member" => Reply::Json(json!({ "apiVersion": 1, "ok": false, "code": "member-target", "message": "Other machine." })),
                        "remote-unsupported" => Reply::Json(json!({ "apiVersion": 1, "ok": false, "code": "remote-exact-unsupported", "message": "Other machine." })),
                        _ => Reply::Status(500),
                    }
                }
                "/api/agent/send-member" => {
                    let msg_id = call.json()["message"]["msgId"].as_str().unwrap().to_owned();
                    match mem_mode.borrow().as_str() {
                        "submitted" => Reply::Json(json!({ "apiVersion": 1, "pid": pid_for_engine, "msgId": msg_id, "outcome": "submitted" })),
                        "not-sent" => Reply::Json(json!({ "apiVersion": 1, "pid": pid_for_engine, "msgId": msg_id, "outcome": "not-sent", "code": "machine-offline", "message": "Offline." })),
                        "unknown" => Reply::Json(json!({ "apiVersion": 1, "pid": pid_for_engine, "msgId": msg_id, "outcome": "unknown" })),
                        _ => Reply::Status(500),
                    }
                }
                _ => Reply::Status(404),
            })
            .await
        }
    };

    let rust_engine = make_side_engine(
        format!("{rust_root}/run"),
        format!("{rust_root}/cfg"),
        rust_peer_path.clone(),
        peer_start.clone(),
        std::process::id(),
        thread_id.clone(),
        peer_id.clone(),
        remote_id.clone(),
    )
    .await;
    let ts_engine = make_side_engine(
        format!("{ts_root}/run"),
        format!("{ts_root}/cfg"),
        ts_peer_path.clone(),
        peer_start.clone(),
        std::process::id(),
        thread_id.clone(),
        peer_id.clone(),
        remote_id.clone(),
    )
    .await;

    // On ~10% of sequences, seed the oldest v0 messages table (no DEFAULT on created_at) before opening (A2).
    if rng.below(10) == 0 {
        for side in [&rust_root, &ts_root] {
            let db = Connection::open(format!("{side}/st/{thread_id}.sqlite")).unwrap();
            db.execute_batch(
                "CREATE TABLE messages (id TEXT PRIMARY KEY, peer_id TEXT, direction TEXT, text TEXT, status TEXT, queue_id TEXT, created_at INTEGER);",
            )
            .unwrap();
        }
    }

    // Open Rust Bridge and TS Bridge.
    let rust_host = OracleHost::new(entrypoint, transport, "codex");
    let rust_env = env(&[
        ("HOME", &rust_root),
        ("CODEX_HOME", &format!("{rust_root}/.codex")),
        ("XDG_RUNTIME_DIR", &format!("{rust_root}/run")),
        ("XDG_STATE_HOME", &format!("{rust_root}/st")),
        ("CLAUDE_CONFIG_DIR", &format!("{rust_root}/cfg")),
    ]);
    let rust_bridge = Bridge::with_env(
        &thread_id,
        &format!("{rust_root}/cfg"),
        &format!("{rust_root}/st"),
        &format!("{rust_root}/unavailable.sock"),
        rust_host.clone(),
        rust_env,
    )
    .unwrap();

    worker
        .ok(
            "open",
            json!({
                "threadId": thread_id,
                "configDir": format!("{ts_root}/cfg"),
                "stateDir": format!("{ts_root}/st"),
                "ipcPath": format!("{ts_root}/unavailable.sock"),
                "transport": transport,
                "entrypoint": entrypoint,
                "remoteAgent": "codex",
                "env": {
                    "HOME": ts_root,
                    "CODEX_HOME": format!("{ts_root}/.codex"),
                    "XDG_RUNTIME_DIR": format!("{ts_root}/run"),
                    "XDG_STATE_HOME": format!("{ts_root}/st"),
                    "CLAUDE_CONFIG_DIR": format!("{ts_root}/cfg"),
                }
            }),
        )
        .await;

    // Start both Bridges with fresh session generations.
    let r_gen = rust_bridge.begin_session(None).unwrap().unwrap();
    rust_bridge.start(&format!("{rust_root}/sock"), &format!("{rust_root}/work"), Some(&r_gen)).await.unwrap();
    let t_gen = worker.ok("beginSession", json!({})).await.as_str().unwrap().to_owned();
    let t_started = worker
        .ok(
            "start",
            json!({ "directory": format!("{ts_root}/sock"), "cwd": format!("{ts_root}/work"), "generation": t_gen }),
        )
        .await;
    let rust_addr = rust_bridge.status().unwrap().to_value()["replyAddress"].as_str().unwrap().to_owned();
    let ts_addr = t_started["replyAddress"].as_str().unwrap().to_owned();

    let fixed_uuids = vec![thread_id.clone(), peer_id.clone(), phone_id.clone(), remote_id.clone()];
    let mut r_norm = Normalizer::new(
        fixed_uuids.clone(),
        vec![
            (rust_addr.clone(), "<own-addr>".into()),
            (socket_path(&rust_addr).unwrap(), "<own-sock>".into()),
            (rust_peer_inbox.address.clone(), "<peer-addr>".into()),
            (rust_peer_path.clone(), "<peer-sock>".into()),
            (rust_root.clone(), "<root>".into()),
        ],
    );
    let mut t_norm = Normalizer::new(
        fixed_uuids,
        vec![
            (ts_addr.clone(), "<own-addr>".into()),
            (socket_path(&ts_addr).unwrap(), "<own-sock>".into()),
            (ts_peer_inbox.address.clone(), "<peer-addr>".into()),
            (ts_peer_path.clone(), "<peer-sock>".into()),
            (ts_root.clone(), "<root>".into()),
        ],
    );

    // Compare registry rows right after start.
    same(
        &r_norm.norm_value(&read_registry_row(&format!("{rust_root}/cfg"), std::process::id())),
        &t_norm.norm_value(&read_registry_row(&format!("{ts_root}/cfg"), worker.pid)),
        &format!("seed={seed} seq={seq_idx} registry row after start"),
    );

    let r_db_path = format!("{rust_root}/st/{thread_id}.sqlite");
    let t_db_path = format!("{ts_root}/st/{thread_id}.sqlite");
    let read_hop = |p: &str| -> Option<String> {
        Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?
            .query_row("SELECT hop_token FROM runtime WHERE singleton=1", [], |r| r.get(0))
            .ok()
            .flatten()
    };
    r_norm.set_own_hop(read_hop(&r_db_path));
    t_norm.set_own_hop(read_hop(&t_db_path));

    let mut sent_local_ids: Vec<(String, String)> = Vec::new();
    let mut sent_member_ids: Vec<(String, String)> = Vec::new();
    let mut sent_sub_ids: Vec<(String, String)> = Vec::new();
    let mut delivered_client_ids: Vec<(String, String)> = Vec::new();

    // Execute 4..=9 seeded actions per sequence.
    let steps = 4 + rng.below(6);
    for step in 0..steps {
        let action = rng.below(21);
        match action {
            // 0: updateRuntime
            0 => {
                let status = *rng.pick(&["idle", "busy", "unknown"]);
                let mode = *rng.pick(&["prompting", "bypass", "unknown"]);
                let approval = *rng.pick(&[None, Some(true), Some(false)]);
                let r_state = match approval {
                    Some(a) => Runtime::with_approval(status, mode, a),
                    None => Runtime::new(status, mode),
                };
                rust_host.0.borrow_mut().runtime = Runtime::new(status, mode);
                worker.ok("host", json!({ "runtime": { "status": status, "mode": mode } })).await;
                if let Some(fut) = rust_bridge.update_runtime(&r_state, false).unwrap() {
                    fut.await;
                }
                worker.ok("updateRuntime", json!({ "status": status, "mode": mode, "approval": approval })).await;
                same(
                    &r_norm.norm_value(&read_registry_row(&format!("{rust_root}/cfg"), std::process::id())),
                    &t_norm.norm_value(&read_registry_row(&format!("{ts_root}/cfg"), worker.pid)),
                    &format!("seed={seed} seq={seq_idx} step={step} registry row after updateRuntime"),
                );
            }
            // 1: setPolicy
            1 => {
                let (pol, pol_str) = *rng.pick(&[
                    (Policy::Default, "default"),
                    (Policy::Accept, "accept"),
                    (Policy::Hold, "hold"),
                    (Policy::Refuse, "refuse"),
                ]);
                let r_res = rust_bridge.set_policy(pol).await.map(|()| Value::Null);
                let t_res = worker.call("setPolicy", json!({ "policy": pol_str })).await;
                assert_eq!(
                    r_res.as_ref().err().map(ToString::to_string),
                    t_res["error"].as_str().map(str::to_owned),
                    "seed={seed} seq={seq_idx} step={step} setPolicy"
                );
                assert_eq!(r_res.is_ok(), t_res["ok"] == true, "seed={seed} seq={seq_idx} step={step} setPolicy ok");
            }
            // 2: sendMessage local
            2 => {
                let notify = rng.below(3) == 0;
                let text_opt = if notify && rng.below(2) == 0 { None } else { Some(format!("msg-{seq_idx}-{step}")) };
                let r_res = norm_result(
                    rust_bridge.send_message(&peer_id, text_opt.as_deref().map(Units::from).as_ref(), notify).await,
                );
                let t_res = worker
                    .call("sendMessage", json!({ "sessionId": peer_id, "text": text_opt, "notifyWhenIdle": notify }))
                    .await;
                if r_res["ok"] == true && t_res["ok"] == true {
                    if let (Some(rm), Some(tm)) =
                        (r_res["value"]["messageId"].as_str(), t_res["value"]["messageId"].as_str())
                    {
                        sent_local_ids.push((rm.to_owned(), tm.to_owned()));
                    }
                    if let (Some(rs), Some(ts)) =
                        (r_res["value"]["subscriptionId"].as_str(), t_res["value"]["subscriptionId"].as_str())
                    {
                        sent_sub_ids.push((rs.to_owned(), ts.to_owned()));
                    }
                }
                assert_eq!(
                    r_norm.norm_value(&r_res),
                    t_norm.norm_value(&t_res),
                    "seed={seed} seq={seq_idx} step={step} sendMessage local"
                );
            }
            // 3: sendMessage self or remote
            3 => {
                if rng.below(3) == 0 {
                    let r_res =
                        norm_result(rust_bridge.send_message(&thread_id, Some(&Units::from("self")), false).await);
                    let t_res = worker
                        .call("sendMessage", json!({ "sessionId": thread_id, "text": "self", "notifyWhenIdle": false }))
                        .await;
                    assert_eq!(
                        r_norm.norm_value(&r_res),
                        t_norm.norm_value(&t_res),
                        "seed={seed} seq={seq_idx} step={step} sendMessage self"
                    );
                } else {
                    let mode = *rng.pick(&[
                        "ok",
                        "machine-offline",
                        "too-large",
                        "rate-limited",
                        "refused",
                        "unknown",
                        "target-unavailable",
                        "500",
                        "list-500",
                        "two-machines",
                    ]);
                    *remote_reply_mode.borrow_mut() = mode.into();
                    let notify = rng.below(4) == 0;
                    let text_opt = Some(format!("rem-{seq_idx}-{step}"));
                    let r_res = norm_result(
                        rust_bridge
                            .send_message(&remote_id, text_opt.as_deref().map(Units::from).as_ref(), notify)
                            .await,
                    );
                    let t_res = worker
                        .call(
                            "sendMessage",
                            json!({ "sessionId": remote_id, "text": text_opt, "notifyWhenIdle": notify }),
                        )
                        .await;
                    assert_eq!(
                        r_norm.norm_value(&r_res),
                        t_norm.norm_value(&t_res),
                        "seed={seed} seq={seq_idx} step={step} sendMessage remote ({mode})"
                    );
                }
            }
            // 4: sendReference (local bound, late, wrong-pid, or member)
            4 => {
                let res_m = *rng.pick(&[
                    "local",
                    "late",
                    "wrong-pid",
                    "expired",
                    "self",
                    "member",
                    "remote-unsupported",
                    "500",
                ]);
                *resolve_mode.borrow_mut() = res_m.into();
                let mem_m = *rng.pick(&["submitted", "not-sent", "unknown", "500"]);
                *member_mode.borrow_mut() = mem_m.into();
                let reference = if res_m == "member" { &member_ref } else { &local_ref };
                let notify = rng.below(4) == 0;
                let text_opt = if notify && rng.below(2) == 0 { None } else { Some(format!("ref-{seq_idx}-{step}")) };
                let r_res = norm_result(
                    rust_bridge.send_reference(reference, text_opt.as_deref().map(Units::from).as_ref(), notify).await,
                );
                let t_res = worker
                    .call(
                        "sendReference",
                        json!({ "reference": reference, "text": text_opt, "notifyWhenIdle": notify }),
                    )
                    .await;
                if res_m == "member"
                    && r_res["ok"] == true
                    && t_res["ok"] == true
                    && let (Some(rm), Some(tm)) =
                        (r_res["value"]["messageId"].as_str(), t_res["value"]["messageId"].as_str())
                {
                    sent_member_ids.push((rm.to_owned(), tm.to_owned()));
                }
                assert_eq!(
                    r_norm.norm_value(&r_res),
                    t_norm.norm_value(&t_res),
                    "seed={seed} seq={seq_idx} step={step} sendReference ({res_m}/{mem_m})"
                );
            }
            // 5: inbound user message (normal, enveloped, duplicate, hop-loop, attachments, wrong target)
            5 => {
                let kind = rng.below(6);
                let msg_id = rng.uuid();
                let content = match kind {
                    0 => format!("plain-{seq_idx}-{step}"),
                    1 => format!(
                        "<cross-session-message from-mode=\"{}\">\nenv-{seq_idx}-{step}\n</cross-session-message>",
                        rng.pick(&["prompting", "bypass"])
                    ),
                    2 => "duplicate-body".to_owned(),
                    3 => {
                        let tok = "c".repeat(24);
                        format!(
                            "<cross-session-message hop-chain=\"{tok}\">\nhop-{seq_idx}-{step}\n</cross-session-message>"
                        )
                    }
                    _ => format!("att-{seq_idx}-{step}"),
                };
                let target_sid = if kind == 5 { rng.uuid() } else { thread_id.clone() };
                let make_fr = |from: &str| {
                    let mut fr = json!({
                        "msgV": 1, "type": "user", "msg_id": msg_id, "from": from, "session_id": target_sid,
                        "message": { "role": "user", "content": content }
                    });
                    if kind == 4 {
                        fr["file_attachments"] = json!([{
                            "path": "/tmp/fake.txt", "file_name": "fake.txt", "file_size": 5, "sha256": "0".repeat(64)
                        }]);
                    }
                    fr
                };
                send_raw_frame(&rust_addr, &make_fr(&rust_peer_inbox.address)).await;
                send_raw_frame(&ts_addr, &make_fr(&ts_peer_inbox.address)).await;
                // Wait for both inboxes to accept & queue, then drain both exclusive queues!
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                rust_bridge.exclusive(async {}).await;
                worker.ok("drain", json!({})).await;
            }
            // 6: inbound receipt for a sent local message
            6 => {
                if let Some((rm, tm)) = sent_local_ids.last().cloned() {
                    let st = *rng.pick(&["held", "delivered", "denied", "expired", "dropped"]);
                    let make_rec = |from: &str, orig: &str| {
                        let mut fr = json!({
                            "msgV": 1, "type": "control", "from": from, "action": "peer_message_status",
                            "orig_msg_id": orig, "status": st
                        });
                        if st == "expired" {
                            fr["status_detail"] = json!("refused");
                            fr["reason"] = json!("Policy refused.");
                        } else if st == "dropped" {
                            fr["drop_reason"] = json!("queue-full");
                            fr["dropped_msg_ids"] = json!([orig]);
                        }
                        fr
                    };
                    send_raw_frame(&rust_addr, &make_rec(&rust_peer_inbox.address, &rm)).await;
                    send_raw_frame(&ts_addr, &make_rec(&ts_peer_inbox.address, &tm)).await;
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    rust_bridge.exclusive(async {}).await;
                    worker.ok("drain", json!({})).await;
                }
            }
            // 7: inbound notify_when_idle
            7 => {
                let sub_id = rng.uuid();
                let make_sub = |from: &str| json!({ "msgV": 1, "type": "control", "from": from, "action": "notify_when_idle", "msg_id": sub_id, "from_mode": "prompting" });
                send_raw_frame(&rust_addr, &make_sub(&rust_peer_inbox.address)).await;
                send_raw_frame(&ts_addr, &make_sub(&ts_peer_inbox.address)).await;
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                rust_bridge.exclusive(async {}).await;
                worker.ok("drain", json!({})).await;
            }
            // 8: inbound peer_idle_notice
            8 => {
                let (rs, ts) = sent_sub_ids.last().cloned().unwrap_or_else(|| {
                    let u = rng.uuid();
                    (u.clone(), u)
                });
                let state = *rng.pick(&["idle", "exited", "weird"]);
                let msg_id = rng.uuid();
                let make_n = |from: &str, orig: &str| {
                    json!({
                        "msgV": 1, "type": "control", "from": from, "action": "peer_idle_notice",
                        "msg_id": msg_id, "orig_msg_id": orig, "state": state, "detail": "done"
                    })
                };
                send_raw_frame(&rust_addr, &make_n(&rust_peer_inbox.address, &rs)).await;
                send_raw_frame(&ts_addr, &make_n(&ts_peer_inbox.address, &ts)).await;
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                rust_bridge.exclusive(async {}).await;
                worker.ok("drain", json!({})).await;
            }
            // 9: change host deliver outcome
            9 => {
                let choice = rng.below(5);
                let (r_mode, t_mode) = match choice {
                    0 => (
                        DeliverMode::Ok("started".into(), Some(format!("turn-{step}"))),
                        json!({ "kind": "ok", "status": "started", "turnId": format!("turn-{step}") }),
                    ),
                    1 => (
                        DeliverMode::Ok("steered".into(), None),
                        json!({ "kind": "ok", "status": "steered", "turnId": null }),
                    ),
                    2 => (
                        DeliverMode::Ok("accepted".into(), None),
                        json!({ "kind": "ok", "status": "accepted", "turnId": null }),
                    ),
                    3 => (DeliverMode::Refused("rejected".into()), json!({ "kind": "refused", "message": "rejected" })),
                    _ => (DeliverMode::Failed("malformed".into()), json!({ "kind": "failed", "message": "malformed" })),
                };
                rust_host.0.borrow_mut().deliver = r_mode;
                worker.ok("host", json!({ "deliver": t_mode })).await;
            }
            // 10: change host inputs (consumed / withdrawn / unknown / error)
            10 => {
                let choice = rng.below(5);
                match choice {
                    0 => {
                        if let Some((rc, tc)) = delivered_client_ids.pop() {
                            let nid = rng.uuid();
                            rust_host.0.borrow_mut().inputs = Inputs {
                                latest: LatestInput::Input(Input { id: nid.clone(), client_id: Some(rc.clone()) }),
                                consumed: vec![Input { id: nid.clone(), client_id: Some(rc) }],
                                lost: Vec::new(),
                                withdrawn: Vec::new(),
                            };
                            rust_host.0.borrow_mut().inputs_err = None;
                            worker
                                .ok(
                                    "host",
                                    json!({
                                        "inputsErr": null,
                                        "inputs": {
                                            "latest": { "id": nid, "clientId": tc },
                                            "consumed": [{ "id": nid, "clientId": tc }],
                                            "lost": [], "withdrawn": []
                                        }
                                    }),
                                )
                                .await;
                        }
                    }
                    1 => {
                        if let Some((rc, tc)) = delivered_client_ids.pop() {
                            rust_host.0.borrow_mut().inputs = Inputs {
                                latest: LatestInput::None,
                                consumed: Vec::new(),
                                lost: Vec::new(),
                                withdrawn: vec![WithdrawnInput {
                                    input: Input { id: String::new(), client_id: Some(rc) },
                                    reason: Some("paste-unverified".into()),
                                }],
                            };
                            rust_host.0.borrow_mut().inputs_err = None;
                            worker
                                .ok(
                                    "host",
                                    json!({
                                        "inputsErr": null,
                                        "inputs": {
                                            "latest": null, "consumed": [], "lost": [],
                                            "withdrawn": [{ "id": "", "clientId": tc, "reason": "paste-unverified" }]
                                        }
                                    }),
                                )
                                .await;
                        }
                    }
                    2 => {
                        rust_host.0.borrow_mut().inputs = Inputs {
                            latest: LatestInput::Unknown,
                            consumed: Vec::new(),
                            lost: Vec::new(),
                            withdrawn: Vec::new(),
                        };
                        rust_host.0.borrow_mut().inputs_err = None;
                        worker
                            .ok(
                                "host",
                                json!({ "inputsErr": null, "inputs": { "latest": "unknown", "consumed": [], "lost": [], "withdrawn": [] } }),
                            )
                            .await;
                    }
                    3 => {
                        rust_host.0.borrow_mut().inputs_err = Some("ipc down".into());
                        worker.ok("host", json!({ "inputsErr": "ipc down" })).await;
                    }
                    _ => {
                        rust_host.0.borrow_mut().inputs = Inputs {
                            latest: LatestInput::None,
                            consumed: Vec::new(),
                            lost: Vec::new(),
                            withdrawn: Vec::new(),
                        };
                        rust_host.0.borrow_mut().inputs_err = None;
                        worker
                            .ok(
                                "host",
                                json!({ "inputsErr": null, "inputs": { "latest": null, "consumed": [], "lost": [], "withdrawn": [] } }),
                            )
                            .await;
                    }
                }
            }
            // 11: setWaits
            11 => {
                let a = rng.below(3) as i64;
                let q = rng.below(3) as i64;
                rust_bridge
                    .set_waits(Waits {
                        approvals: a,
                        questions: q,
                        approval_at: (a > 0).then_some(1000),
                        question_at: (q > 0).then_some(2000),
                    })
                    .unwrap();
                worker
                    .ok(
                        "setWaits",
                        json!({
                            "approvals": a, "questions": q,
                            "approvalAt": if a > 0 { json!(1000) } else { Value::Null },
                            "questionAt": if q > 0 { json!(2000) } else { Value::Null }
                        }),
                    )
                    .await;
            }
            // 12: exactReceipt via outbox
            12 => {
                if let Some((rm, tm)) = sent_member_ids.last().cloned() {
                    let r_start = process_start(std::process::id()).await.unwrap();
                    let t_start = process_start(worker.pid).await.unwrap();
                    let st = *rng.pick(&["held", "delivered", "dropped"]);
                    let r_rep = post_outbox_json(
                        &rust_addr,
                        &json!({ "exactReceipt": {
                            "runtimeSessionId": thread_id, "pid": std::process::id(), "procStart": r_start,
                            "reference": member_ref, "msgIds": [rm], "status": st
                        }}),
                    )
                    .await;
                    let t_rep = post_outbox_json(
                        &ts_addr,
                        &json!({ "exactReceipt": {
                            "runtimeSessionId": thread_id, "pid": worker.pid, "procStart": t_start,
                            "reference": member_ref, "msgIds": [tm], "status": st
                        }}),
                    )
                    .await;
                    assert_eq!(r_rep, t_rep, "seed={seed} seq={seq_idx} step={step} exactReceipt");
                }
            }
            // 13: beginSession or setTarget
            13 => {
                if rng.below(2) == 0 {
                    let _ = rust_bridge.begin_session(None).unwrap();
                    let _ = worker.ok("beginSession", json!({})).await;
                } else {
                    let target =
                        if rng.below(2) == 0 { ("desktop", "/tmp/d.sock") } else { ("app-server", "/tmp/a.sock") };
                    rust_bridge.set_target(&Target { kind: target.0.into(), path: target.1.into() }).unwrap();
                    worker.ok("setTarget", json!({ "kind": target.0, "path": target.1 })).await;
                }
            }
            // 15: lost inputs
            15 => {
                if let Some((rc, tc)) = delivered_client_ids.pop() {
                    rust_host.0.borrow_mut().inputs = Inputs {
                        latest: LatestInput::None,
                        consumed: Vec::new(),
                        lost: vec![Input { id: String::new(), client_id: Some(rc) }],
                        withdrawn: Vec::new(),
                    };
                    rust_host.0.borrow_mut().inputs_err = None;
                    worker
                        .ok(
                            "host",
                            json!({
                                "inputsErr": null,
                                "inputs": { "latest": null, "consumed": [], "lost": [{ "id": "", "clientId": tc }], "withdrawn": [] }
                            }),
                        )
                        .await;
                }
            }
            // 16: agy queue checkpoint
            16 => {
                let cp = *rng.pick(&[None, Some(None), Some(Some(1_900_000_000_000i64))]);
                rust_host.0.borrow_mut().agy_checkpoint = cp;
                let value = match cp {
                    None => json!("unset"),
                    Some(None) => Value::Null,
                    Some(Some(at)) => json!(at),
                };
                worker.ok("host", json!({ "agyCheckpoint": value })).await;
            }
            // 17, 18: DB write failure trigger on one status (removed before close)
            17 | 18 => {
                let (table, status) = *rng.pick(&[
                    ("messages", "socket-written"),
                    ("messages", "started"),
                    ("messages", "accepted"),
                    ("messages", "not-sent"),
                    ("messages", "dropped"),
                    ("messages", "held"),
                    ("idle_requests", "sent"),
                    ("idle_requests", "submitting"),
                ]);
                let sql = format!(
                    "CREATE TRIGGER IF NOT EXISTS broken BEFORE UPDATE ON {table} \
                     WHEN NEW.status='{status}' BEGIN SELECT RAISE(FAIL,'no space'); END"
                );
                for db in [&r_db_path, &t_db_path] {
                    let db = Connection::open(db).unwrap();
                    db.execute_batch("DROP TRIGGER IF EXISTS broken").unwrap();
                    if step % 3 > 0 {
                        db.execute_batch(&sql).unwrap();
                    }
                }
            }
            // 19: phone input and send to the phone row
            19 => {
                let phone_name = *rng.pick(&["Phone", "peer-alpha"]);
                let row = |cfg: &str, ppath: &str| {
                    json!({
                        "pid": peer_pid, "sessionId": phone_id, "messagingSocketPath": ppath, "cwd": cfg,
                        "peerProtocol": 1, "peerFeatures": [], "startedAt": 1700000000000i64,
                        "entrypoint": "asb-relay", "name": phone_name, "procStart": peer_start
                    })
                };
                write(
                    &format!("{rust_root}/cfg/sessions/{peer_pid}.json"),
                    &row(&format!("{rust_root}/cfg"), &rust_peer_path),
                );
                write(
                    &format!("{ts_root}/cfg/sessions/{peer_pid}.json"),
                    &row(&format!("{ts_root}/cfg"), &ts_peer_path),
                );
                let msg_id = rng.uuid();
                let body = *rng.pick(&["from the phone", "/clear", " two\nlines "]);
                let frame = |from: &str| json!({ "msgV": 1, "type": "phone-input", "msg_id": msg_id, "from": from, "session_id": thread_id, "text": body });
                send_raw_frame(&rust_addr, &frame(&rust_peer_inbox.address)).await;
                send_raw_frame(&ts_addr, &frame(&ts_peer_inbox.address)).await;
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                rust_bridge.exclusive(async {}).await;
                worker.ok("drain", json!({})).await;
                let r_res = norm_result(
                    rust_bridge.send_message(&phone_id, Some(&Units::from("to the phone")), step % 2 == 0).await,
                );
                let t_res = worker
                    .call(
                        "sendMessage",
                        json!({ "sessionId": phone_id, "text": "to the phone", "notifyWhenIdle": step % 2 == 0 }),
                    )
                    .await;
                assert_eq!(
                    r_norm.norm_value(&r_res),
                    t_norm.norm_value(&t_res),
                    "seed={seed} seq={seq_idx} step={step} to the phone"
                );
                write_peer_row(&format!("{rust_root}/cfg"), &rust_peer_path, &peer_id, peer_name);
                write_peer_row(&format!("{ts_root}/cfg"), &ts_peer_path, &peer_id, peer_name);
            }
            // 14: oversized sendMessage
            _ => {
                if action != 14 {
                    continue;
                }
                let big = "x".repeat(MAX_LINE_LENGTH);
                let r_res =
                    norm_result(rust_bridge.send_message(&peer_id, Some(&Units::from(big.as_str())), false).await);
                let t_res = worker
                    .call("sendMessage", json!({ "sessionId": peer_id, "text": big, "notifyWhenIdle": false }))
                    .await;
                assert_eq!(
                    r_norm.norm_value(&r_res),
                    t_norm.norm_value(&t_res),
                    "seed={seed} seq={seq_idx} step={step} oversized"
                );
            }
        }

        // Collect and compare host deliveries after each step.
        let r_subs = rust_host.drain_submissions();
        let t_subs = worker.ok("submissions", json!({})).await.as_array().unwrap().clone();
        for (rs, ts) in r_subs.iter().zip(t_subs.iter()) {
            if let (Some(rc), Some(tc)) = (rs["inputId"].as_str(), ts["inputId"].as_str()) {
                delivered_client_ids.push((rc.to_owned(), tc.to_owned()));
            }
        }
        same(
            &r_norm.norm_value(&Value::Array(r_subs)),
            &t_norm.norm_value(&Value::Array(t_subs)),
            &format!("seed={seed} seq={seq_idx} step={step} submissions mismatch"),
        );
    }

    for db in [&r_db_path, &t_db_path] {
        Connection::open(db).unwrap().execute_batch("DROP TRIGGER IF EXISTS broken").unwrap();
    }

    // Compare status() before close (key order included).
    let r_status = rust_bridge.status().unwrap().to_value();
    let t_status = worker.ok("status", json!({})).await;
    same(
        &r_norm.norm_value(&r_status),
        &t_norm.norm_value(&t_status),
        &format!("seed={seed} seq={seq_idx} status mismatch"),
    );

    // Close both Bridges and verify registry row removal on both sides.
    rust_bridge.close().await.unwrap();
    worker.ok("close", json!({})).await;
    assert!(
        !Path::new(&format!("{rust_root}/cfg/sessions/{}.json", std::process::id())).exists(),
        "seed={seed} seq={seq_idx} Rust registry row left after close"
    );
    assert!(
        !Path::new(&format!("{ts_root}/cfg/sessions/{}.json", worker.pid)).exists(),
        "seed={seed} seq={seq_idx} TS registry row left after close"
    );
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    // Compare emitted peer socket frames (key order included).
    let rf = norm_frames(&rust_frames, &mut r_norm);
    let tf = norm_frames(&ts_frames, &mut t_norm);
    same(&rf, &tf, &format!("seed={seed} seq={seq_idx} peer frames mismatch"));

    // Compare all 7 SQLite tables after close!
    let r_tables: Value = serde_json::to_value(read_all_tables(&r_db_path)).unwrap();
    let t_tables: Value = serde_json::to_value(read_all_tables(&t_db_path)).unwrap();
    assert_eq!(
        r_norm.norm_value(&r_tables),
        t_norm.norm_value(&t_tables),
        "seed={seed} seq={seq_idx} SQLite tables mismatch"
    );

    drop(rust_engine);
    drop(ts_engine);
    rust_peer_inbox.close().await.unwrap();
    ts_peer_inbox.close().await.unwrap();
    let _ = fs::remove_dir_all(&seq_dir);
}

async fn run_seed(seed: u32) {
    let root = temporary(&format!("asb-oracle-{seed}-"));
    let root_str = text(root.path());
    let mut worker = TsWorker::start(&root_str).await;
    let count: usize = std::env::var("ASB_SEQUENCES").ok().and_then(|s| s.parse().ok()).unwrap_or(500);
    for seq in 0..count {
        run_one_sequence(&mut worker, &root_str, seed, seq).await;
    }
    worker.exit().await;
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn two_way_oracle_seed_1337() {
    run(run_seed(std::env::var("ASB_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1337)));
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn two_way_oracle_seed_202604() {
    run(run_seed(202604));
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn mixed_pairs_ts_to_rust_and_rust_to_ts() {
    run(async {
        let root = temporary("asb-mixed-pairs-");
        let root_str = text(root.path());
        let config_dir = format!("{root_str}/cfg");
        let sock_dir = format!("{root_str}/sock");
        let work_dir = format!("{root_str}/work");
        let rust_state = format!("{root_str}/st-r");
        let ts_state = format!("{root_str}/st-t");
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&sock_dir);
        make_dir(&work_dir);
        make_dir(&rust_state);
        make_dir(&ts_state);

        let mut worker = TsWorker::start(&root_str).await;
        let rust_id = random_uuid();
        let ts_id = random_uuid();

        let rust_host = OracleHost::new("codex-asb-bridge", "desktop", "codex");
        let rust_env = env(&[
            ("HOME", &root_str),
            ("CODEX_HOME", &format!("{root_str}/.codex")),
            ("XDG_RUNTIME_DIR", &format!("{root_str}/run")),
            ("XDG_STATE_HOME", &rust_state),
            ("CLAUDE_CONFIG_DIR", &config_dir),
        ]);
        let rust_bridge = Bridge::with_env(
            &rust_id,
            &config_dir,
            &rust_state,
            &format!("{root_str}/u.sock"),
            rust_host.clone(),
            rust_env,
        )
        .unwrap();
        let rg = rust_bridge.begin_session(None).unwrap().unwrap();
        rust_bridge.start(&sock_dir, &work_dir, Some(&rg)).await.unwrap();
        if let Some(fut) = rust_bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }

        worker
            .ok(
                "open",
                json!({
                    "threadId": ts_id, "configDir": config_dir, "stateDir": ts_state,
                    "ipcPath": format!("{root_str}/u.sock"), "transport": "desktop",
                    "entrypoint": "codex-asb-bridge", "remoteAgent": "codex"
                }),
            )
            .await;
        let tg = worker.ok("beginSession", json!({})).await.as_str().unwrap().to_owned();
        worker.ok("start", json!({ "directory": sock_dir, "cwd": work_dir, "generation": tg })).await;
        worker.ok("updateRuntime", json!({ "status": "idle", "mode": "prompting" })).await;

        // 1. TS -> Rust: direct delivery, hold + release (receipt back to TS), refuse (receipt back to TS).
        let s1 = worker
            .ok("sendMessage", json!({ "sessionId": rust_id, "text": "hello from TS", "notifyWhenIdle": false }))
            .await;
        assert_eq!(s1["status"], "socket-written");
        until(|| (!rust_host.0.borrow().submissions.is_empty()).then_some(())).await;
        let r_sub = rust_host.drain_submissions();
        assert!(r_sub[0]["text"].as_str().unwrap().ends_with("\nhello from TS"));

        rust_bridge.set_policy(Policy::Hold).await.unwrap();
        let s2 = worker
            .ok("sendMessage", json!({ "sessionId": rust_id, "text": "hold in rust", "notifyWhenIdle": false }))
            .await;
        let s2_id = s2["messageId"].as_str().unwrap().to_owned();
        until(|| (rust_bridge.status().unwrap().to_value()["heldCount"] == 1).then_some(())).await;
        // Wait for TS to see held receipt from Rust.
        for _ in 0..100 {
            let st = worker.ok("status", json!({})).await;
            if st["messages"].as_array().unwrap().iter().any(|m| m["id"] == s2_id && m["status"] == "held") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        rust_bridge.set_policy(Policy::Accept).await.unwrap();
        until(|| (!rust_host.0.borrow().submissions.is_empty()).then_some(())).await;
        let _ = rust_host.drain_submissions();
        let mut saw_delivered = false;
        for _ in 0..100 {
            let st = worker.ok("status", json!({})).await;
            if st["messages"].as_array().unwrap().iter().any(|m| m["id"] == s2_id && m["status"] == "delivered") {
                saw_delivered = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(saw_delivered, "TS did not receive delivered receipt from Rust");

        // 2. Rust -> TS: direct delivery, hold + refuse (receipt back to Rust), idle subscribe + notice!
        let r1 = rust_bridge.send_message(&ts_id, Some(&Units::from("hello from Rust")), false).await.unwrap();
        assert_eq!(r1.status.as_deref(), Some("socket-written"));
        let mut t_subs = Vec::new();
        for _ in 0..100 {
            t_subs = worker.ok("submissions", json!({})).await.as_array().unwrap().clone();
            if !t_subs.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(t_subs.len(), 1);
        assert!(t_subs[0]["text"].as_str().unwrap().ends_with("\nhello from Rust"));

        worker.ok("setPolicy", json!({ "policy": "refuse" })).await;
        let r2 = rust_bridge.send_message(&ts_id, Some(&Units::from("refused by TS")), false).await.unwrap();
        let r2_id = r2.message_id.unwrap();
        until(|| {
            let st = rust_bridge.status().unwrap().to_value();
            st["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == r2_id && m["status"] == "refused")
                .then_some(())
        })
        .await;

        // Idle notice from TS -> Rust when TS becomes idle.
        worker.ok("setPolicy", json!({ "policy": "accept" })).await;
        // Consume TS's unread peer input first so TS can become idle!
        let ts_input_id = t_subs[0]["inputId"].as_str().unwrap().to_owned();
        let nid = random_uuid();
        worker
            .ok(
                "host",
                json!({
                    "runtime": { "status": "busy", "mode": "prompting" },
                    "inputs": { "latest": { "id": nid, "clientId": ts_input_id }, "consumed": [{ "id": nid, "clientId": ts_input_id }], "lost": [], "withdrawn": [] }
                }),
            )
            .await;
        worker.ok("updateRuntime", json!({ "status": "busy", "mode": "prompting" })).await;
        let sub = rust_bridge.send_message(&ts_id, None, true).await.unwrap().subscription_id.unwrap();
        worker.ok("host", json!({ "runtime": { "status": "idle", "mode": "prompting" } })).await;
        worker.ok("updateRuntime", json!({ "status": "idle", "mode": "prompting" })).await;
        until(|| (!rust_host.0.borrow().submissions.is_empty()).then_some(())).await;
        let idle_sub = rust_host.drain_submissions();
        assert!(idle_sub[0]["text"].as_str().unwrap().contains(&format!("\"subscriptionId\":\"{sub}\"")));
        assert!(idle_sub[0]["text"].as_str().unwrap().contains("\"state\":\"idle\""));

        // Close TS while Rust has a waiting idle subscription -> Rust receives exited notice!
        worker.ok("host", json!({ "runtime": { "status": "busy", "mode": "prompting" } })).await;
        worker.ok("updateRuntime", json!({ "status": "busy", "mode": "prompting" })).await;
        let sub2 = rust_bridge.send_message(&ts_id, None, true).await.unwrap().subscription_id.unwrap();
        worker.ok("close", json!({})).await;
        until(|| (!rust_host.0.borrow().submissions.is_empty()).then_some(())).await;
        let exit_sub = rust_host.drain_submissions();
        assert!(exit_sub[0]["text"].as_str().unwrap().contains(&format!("\"subscriptionId\":\"{sub2}\"")));
        assert!(exit_sub[0]["text"].as_str().unwrap().contains("\"state\":\"exited\""));

        rust_bridge.close().await.unwrap();
        worker.exit().await;
    });
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn shared_database_alternating_ts_and_rust() {
    run(async {
        let root = temporary("asb-shared-db-");
        let root_str = text(root.path());
        let config_dir = format!("{root_str}/cfg");
        let state_dir = format!("{root_str}/st");
        let sock_dir = format!("{root_str}/sock");
        let work_dir = format!("{root_str}/work");
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&state_dir);
        make_dir(&sock_dir);
        make_dir(&work_dir);

        let peer_pid = std::os::unix::process::parent_id();
        let peer_id = random_uuid();
        let peer_frames = Frames::default();
        let peer_inbox = inbox(&sock_dir, collect(&peer_frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
        let peer_start = process_start(peer_pid).await.unwrap();
        write(
            &format!("{config_dir}/sessions/{peer_pid}.json"),
            &json!({ "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": socket_path(&peer_inbox.address).unwrap(),
                "cwd": work_dir, "peerProtocol": 1, "peerFeatures": ["notify_idle"], "procStart": peer_start }),
        );

        let thread_id = random_uuid();
        let ipc_path = format!("{root_str}/u.sock");
        let mut worker = TsWorker::start(&root_str).await;

        // Turn 1 (TS): open, start, send a message, update runtime, set policy hold, close.
        worker
            .ok(
                "open",
                json!({ "threadId": thread_id, "configDir": config_dir, "stateDir": state_dir,
                    "ipcPath": ipc_path, "transport": "desktop", "entrypoint": "codex-asb-bridge", "remoteAgent": "codex" }),
            )
            .await;
        let g1 = worker.ok("beginSession", json!({})).await.as_str().unwrap().to_owned();
        worker.ok("start", json!({ "directory": sock_dir, "cwd": work_dir, "generation": g1 })).await;
        worker.ok("updateRuntime", json!({ "status": "idle", "mode": "prompting" })).await;
        let sent_ts = worker
            .ok("sendMessage", json!({ "sessionId": peer_id, "text": "from TS turn 1", "notifyWhenIdle": true }))
            .await;
        let ts_msg_id = sent_ts["messageId"].as_str().unwrap().to_owned();
        worker.ok("setPolicy", json!({ "policy": "hold" })).await;
        worker.ok("close", json!({})).await;
        let snap_after_ts1 = read_all_tables(&format!("{state_dir}/{thread_id}.sqlite"));

        // Turn 2 (Rust): open the EXACT same DB, verify policy/messages, start, receive receipt for TS's message, send from Rust, set policy accept, close.
        let rust_host = OracleHost::new("codex-asb-bridge", "desktop", "codex");
        let rust_bridge = Bridge::new(&thread_id, &config_dir, &state_dir, &ipc_path, rust_host.clone()).unwrap();
        assert_eq!(rust_bridge.policy().unwrap(), Policy::Hold);
        assert_eq!(rust_bridge.status().unwrap().to_value()["messages"][0]["id"], ts_msg_id);
        let g2 = rust_bridge.begin_session(None).unwrap().unwrap();
        rust_bridge.start(&sock_dir, &work_dir, Some(&g2)).await.unwrap();
        if let Some(fut) = rust_bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }
        // Receipt for TS's earlier message arrives while Rust owns the DB!
        send_raw_frame(
            rust_bridge.status().unwrap().to_value()["replyAddress"].as_str().unwrap(),
            &json!({ "msgV": 1, "type": "control", "from": peer_inbox.address, "action": "peer_message_status", "orig_msg_id": ts_msg_id, "status": "delivered" }),
        )
        .await;
        until(|| {
            rust_bridge.status().unwrap().to_value()["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == ts_msg_id && m["status"] == "delivered")
                .then_some(())
        })
        .await;
        let sent_rust =
            rust_bridge.send_message(&peer_id, Some(&Units::from("from Rust turn 2")), false).await.unwrap();
        let rust_msg_id = sent_rust.message_id.unwrap();
        rust_bridge.set_policy(Policy::Accept).await.unwrap();
        rust_bridge.close().await.unwrap();

        // Turn 3 (TS): re-open the EXACT same DB and verify both TS's updated message and Rust's sent message!
        worker
            .ok(
                "open",
                json!({ "threadId": thread_id, "configDir": config_dir, "stateDir": state_dir,
                    "ipcPath": ipc_path, "transport": "desktop", "entrypoint": "codex-asb-bridge", "remoteAgent": "codex" }),
            )
            .await;
        let ts_status = worker.ok("status", json!({})).await;
        assert_eq!(ts_status["inboundPolicy"], "accept");
        let msgs = ts_status["messages"].as_array().unwrap();
        assert!(msgs.iter().any(|m| m["id"] == ts_msg_id && m["status"] == "delivered"));
        assert!(msgs.iter().any(|m| m["id"] == rust_msg_id && m["status"] == "socket-written"));
        worker.ok("close", json!({})).await;
        let snap_after_ts3 = read_all_tables(&format!("{state_dir}/{thread_id}.sqlite"));
        assert_eq!(snap_after_ts1.keys().collect::<Vec<_>>(), snap_after_ts3.keys().collect::<Vec<_>>());
        assert!(peers(&config_dir).unwrap().iter().all(|p| p.session_id != thread_id));

        peer_inbox.close().await.unwrap();
        worker.exit().await;
    });
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn two_way_oracle_edge_faults_a1_a3_a6_and_engine_never() {
    run(async {
        let root = temporary("asb-oracle-edge-");
        let root_str = text(root.path());
        let rust_root = format!("{root_str}/r");
        let ts_root = format!("{root_str}/t");
        for side in [&rust_root, &ts_root] {
            make_dir(&format!("{side}/cfg/sessions"));
            make_dir(&format!("{side}/st"));
            make_dir(&format!("{side}/sock"));
            make_dir(&format!("{side}/work"));
            make_dir(&format!("{side}/run"));
        }

        let thread_id = random_uuid();
        let peer_id = random_uuid();
        let peer_pid = std::os::unix::process::parent_id();
        let peer_start = process_start(peer_pid).await.unwrap();

        let rust_frames = Frames::default();
        let ts_frames = Frames::default();
        let rust_peer =
            inbox(&format!("{rust_root}/sock"), collect(&rust_frames), Some(&format!("{peer_pid}.sock")), None)
                .unwrap();
        let ts_peer =
            inbox(&format!("{ts_root}/sock"), collect(&ts_frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
        for (side, addr) in [(&rust_root, &rust_peer.address), (&ts_root, &ts_peer.address)] {
            write(
                &format!("{side}/cfg/sessions/{peer_pid}.json"),
                &json!({ "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": socket_path(addr).unwrap(),
                    "cwd": format!("{side}/work"), "peerProtocol": 1, "peerFeatures": ["notify_idle"], "procStart": peer_start }),
            );
        }

        // Engine that NEVER replies on /api/agent/resolve-bound (tests 5 s timeout parity).
        let rust_engine = fake_engine(&format!("{rust_root}/run"), |_| Reply::Never).await;
        let ts_engine = fake_engine(&format!("{ts_root}/run"), |_| Reply::Never).await;

        let rust_host = OracleHost::new("codex-asb-bridge", "desktop", "codex");
        let rust_env = env(&[
            ("HOME", &rust_root),
            ("CODEX_HOME", &format!("{rust_root}/.codex")),
            ("XDG_RUNTIME_DIR", &format!("{rust_root}/run")),
            ("XDG_STATE_HOME", &format!("{rust_root}/st")),
            ("CLAUDE_CONFIG_DIR", &format!("{rust_root}/cfg")),
        ]);
        let rust_bridge = Bridge::with_env(
            &thread_id,
            &format!("{rust_root}/cfg"),
            &format!("{rust_root}/st"),
            &format!("{rust_root}/u.sock"),
            rust_host.clone(),
            rust_env,
        )
        .unwrap();
        let rg = rust_bridge.begin_session(None).unwrap().unwrap();
        rust_bridge.start(&format!("{rust_root}/sock"), &format!("{rust_root}/work"), Some(&rg)).await.unwrap();

        let mut worker = TsWorker::start(&root_str).await;
        worker
            .ok(
                "open",
                json!({
                    "threadId": thread_id, "configDir": format!("{ts_root}/cfg"), "stateDir": format!("{ts_root}/st"),
                    "ipcPath": format!("{ts_root}/u.sock"), "transport": "desktop", "entrypoint": "codex-asb-bridge", "remoteAgent": "codex",
                    "env": { "HOME": ts_root, "CODEX_HOME": format!("{ts_root}/.codex"), "XDG_RUNTIME_DIR": format!("{ts_root}/run"),
                        "XDG_STATE_HOME": format!("{ts_root}/st"), "CLAUDE_CONFIG_DIR": format!("{ts_root}/cfg") }
                }),
            )
            .await;
        let tg = worker.ok("beginSession", json!({})).await.as_str().unwrap().to_owned();
        worker
            .ok(
                "start",
                json!({ "directory": format!("{ts_root}/sock"), "cwd": format!("{ts_root}/work"), "generation": tg }),
            )
            .await;

        // 1. Engine never answers -> both time out after 5 s with identical engine-unavailable SendRefused.
        let local_ref = format!("asb:1/{}/codex/{}/codex:{peer_id}", "a".repeat(16), "ab".repeat(16));
        let (r_res, t_res) = tokio::join!(
            async { norm_result(rust_bridge.send_reference(&local_ref, Some(&Units::from("never")), false).await) },
            worker.call("sendReference", json!({ "reference": local_ref, "text": "never", "notifyWhenIdle": false })),
        );
        assert_eq!(r_res, t_res, "engine Reply::Never mismatch");

        // 2. A6: runtime mode changes during slow inputs() -> both keep initial mode read before outgoingHops().
        if let Some(fut) = rust_bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }
        worker.ok("updateRuntime", json!({ "status": "idle", "mode": "prompting" })).await;
        rust_host.0.borrow_mut().inputs_delay_ms = 60;
        worker.ok("host", json!({ "inputsDelayMs": 60 })).await;

        let rb = rust_bridge.clone();
        let pid_clone = peer_id.clone();
        let r_send =
            tokio::task::spawn_local(async move { rb.send_message(&pid_clone, Some(&Units::from("a6")), false).await });
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        let _ = rust_bridge.update_runtime(&Runtime::new("busy", "bypass"), false).unwrap();
        let r_a6 = r_send.await.unwrap().unwrap();
        assert_eq!(r_a6.status.as_deref(), Some("socket-written"));
        until(|| (!rust_frames.borrow().is_empty()).then_some(())).await;
        let r_content = rust_frames.borrow()[0].content().unwrap().to_string_lossy();
        assert!(r_content.contains("from-mode=\"prompting\""), "{r_content}");

        // 3. Close both and compare post-close closed-database error message (A7).
        rust_bridge.close().await.unwrap();
        worker.ok("close", json!({})).await;
        let r_closed = rust_bridge.policy().unwrap_err().to_string();
        let t_closed = worker.call("policy", json!({})).await["error"].as_str().unwrap().to_owned();
        assert_eq!(r_closed, t_closed, "closed DB error mismatch");

        drop(rust_engine);
        drop(ts_engine);
        rust_peer.close().await.unwrap();
        ts_peer.close().await.unwrap();
        worker.exit().await;
    });
}

/// Child-process helper for `two_way_oracle_stderr_three_fixed_lines_match_baseline` so Rust's
/// `log_error` output is captured on real fd 2 without touching the parent test process.
#[test]
#[ignore = "invoked as child by two_way_oracle_stderr_three_fixed_lines_match_baseline"]
fn stderr_rust_child_helper() {
    let Ok(rust_root) = std::env::var("ASB_STDERR_HELPER_DIR") else {
        return;
    };
    let thread_id = std::env::var("ASB_STDERR_HELPER_THREAD").unwrap();
    let peer_id = std::env::var("ASB_STDERR_HELPER_PEER").unwrap();
    run(async move {
        let peer_pid = std::os::unix::process::parent_id();
        let peer_start = process_start(peer_pid).await.unwrap();
        let frames = Frames::default();
        let peer_inbox =
            inbox(&format!("{rust_root}/sock"), collect(&frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
        write(
            &format!("{rust_root}/cfg/sessions/{peer_pid}.json"),
            &json!({
                "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": socket_path(&peer_inbox.address).unwrap(),
                "cwd": format!("{rust_root}/work"), "peerProtocol": 1, "peerFeatures": ["notify_idle"],
                "procStart": peer_start
            }),
        );
        let host = OracleHost::new("codex-asb-bridge", "desktop", "codex");
        let rust_env = env(&[
            ("HOME", &rust_root),
            ("CODEX_HOME", &format!("{rust_root}/.codex")),
            ("XDG_RUNTIME_DIR", &format!("{rust_root}/run")),
            ("XDG_STATE_HOME", &format!("{rust_root}/st")),
            ("CLAUDE_CONFIG_DIR", &format!("{rust_root}/cfg")),
        ]);
        let bridge = Bridge::with_env(
            &thread_id,
            &format!("{rust_root}/cfg"),
            &format!("{rust_root}/st"),
            &format!("{rust_root}/u.sock"),
            host.clone(),
            rust_env,
        )
        .unwrap();
        let g = bridge.begin_session(None).unwrap().unwrap();
        bridge.start(&format!("{rust_root}/sock"), &format!("{rust_root}/work"), Some(&g)).await.unwrap();
        let addr = bridge.status().unwrap().to_value()["replyAddress"].as_str().unwrap().to_owned();
        let db_path = format!("{rust_root}/st/{thread_id}.sqlite");

        // 1. Trigger "Peer message handling failed; inspect bridge status."
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch("CREATE TRIGGER fail_recv BEFORE INSERT ON messages BEGIN SELECT RAISE(FAIL,'recv'); END")
            .unwrap();
        send_raw_frame(
            &addr,
            &json!({
                "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": peer_inbox.address,
                "session_id": thread_id, "message": { "role": "user", "content": "fail recv" }
            }),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        bridge.exclusive(async {}).await;
        db.execute_batch("DROP TRIGGER fail_recv").unwrap();

        // 2. Trigger "Inbound state update failed."
        send_raw_frame(
            &addr,
            &json!({
                "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": peer_inbox.address,
                "session_id": thread_id, "message": { "role": "user", "content": "for sync fail" }
            }),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        bridge.exclusive(async {}).await;
        let sub = host.drain_submissions();
        let cid = sub[0]["inputId"].as_str().unwrap().to_owned();
        host.0.borrow_mut().inputs = Inputs {
            latest: LatestInput::Input(Input { id: random_uuid(), client_id: Some(cid.clone()) }),
            consumed: vec![Input { id: random_uuid(), client_id: Some(cid) }],
            lost: Vec::new(),
            withdrawn: Vec::new(),
        };
        db.execute_batch(
            "CREATE TRIGGER fail_sync BEFORE UPDATE ON messages WHEN NEW.awaiting_input=0 BEGIN SELECT RAISE(FAIL,'sync'); END",
        )
        .unwrap();
        if let Some(fut) = bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }
        db.execute_batch("DROP TRIGGER fail_sync").unwrap();

        // 3. Trigger "Idle expiry failed." (outgoing subscription only expires on timer, never flushed).
        db.execute(
            "INSERT INTO idle_requests VALUES (?,?,?,?,?,'waiting',?)",
            params![random_uuid(), peer_id, peer_inbox.address, peer_start, "out", js::now_ms() + 80],
        )
        .unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_exp BEFORE UPDATE ON idle_requests WHEN NEW.status='expired' BEGIN SELECT RAISE(FAIL,'exp'); END",
        )
        .unwrap();
        bridge.set_policy(Policy::Default).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
        bridge.exclusive(async {}).await;
        db.execute_batch("DROP TRIGGER fail_exp").unwrap();

        bridge.close().await.unwrap();
        peer_inbox.close().await.unwrap();
    });
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn two_way_oracle_stderr_three_fixed_lines_match_baseline() {
    run(async {
        let root = temporary("asb-oracle-stderr-");
        let root_str = text(root.path());
        let rust_root = format!("{root_str}/r");
        let ts_root = format!("{root_str}/t");
        for side in [&rust_root, &ts_root] {
            make_dir(&format!("{side}/cfg/sessions"));
            make_dir(&format!("{side}/st"));
            make_dir(&format!("{side}/sock"));
            make_dir(&format!("{side}/work"));
            make_dir(&format!("{side}/run"));
        }
        let thread_id = random_uuid();
        let peer_id = random_uuid();

        // Run Rust side in a child process to capture genuine fd 2 stderr.
        let mut child_cmd = Command::new(std::env::current_exe().unwrap());
        child_cmd
            .args(["--exact", "bridge_oracle::stderr_rust_child_helper", "--ignored", "--nocapture"])
            .env("ASB_STDERR_HELPER_DIR", &rust_root)
            .env("ASB_STDERR_HELPER_THREAD", &thread_id)
            .env("ASB_STDERR_HELPER_PEER", &peer_id)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let rust_out = child_cmd.output().await.unwrap();
        assert!(rust_out.status.success(), "Rust child failed: {}", String::from_utf8_lossy(&rust_out.stderr));
        let rust_stderr = String::from_utf8_lossy(&rust_out.stderr).into_owned();

        // Run the identical 3-trigger sequence on baseline TS Bridge.
        let peer_pid = std::os::unix::process::parent_id();
        let peer_start = process_start(peer_pid).await.unwrap();
        let ts_frames = Frames::default();
        let ts_peer =
            inbox(&format!("{ts_root}/sock"), collect(&ts_frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
        write(
            &format!("{ts_root}/cfg/sessions/{peer_pid}.json"),
            &json!({
                "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": socket_path(&ts_peer.address).unwrap(),
                "cwd": format!("{ts_root}/work"), "peerProtocol": 1, "peerFeatures": ["notify_idle"],
                "procStart": peer_start
            }),
        );
        let mut worker = TsWorker::start(&root_str).await;
        worker
            .ok(
                "open",
                json!({
                    "threadId": thread_id, "configDir": format!("{ts_root}/cfg"), "stateDir": format!("{ts_root}/st"),
                    "ipcPath": format!("{ts_root}/u.sock"), "transport": "desktop", "entrypoint": "codex-asb-bridge",
                    "remoteAgent": "codex",
                    "env": { "HOME": ts_root, "CODEX_HOME": format!("{ts_root}/.codex"), "XDG_RUNTIME_DIR": format!("{ts_root}/run"),
                        "XDG_STATE_HOME": format!("{ts_root}/st"), "CLAUDE_CONFIG_DIR": format!("{ts_root}/cfg") }
                }),
            )
            .await;
        let tg = worker.ok("beginSession", json!({})).await.as_str().unwrap().to_owned();
        let ts_addr = worker
            .ok(
                "start",
                json!({ "directory": format!("{ts_root}/sock"), "cwd": format!("{ts_root}/work"), "generation": tg }),
            )
            .await["replyAddress"]
            .as_str()
            .unwrap()
            .to_owned();
        let db = Connection::open(format!("{ts_root}/st/{thread_id}.sqlite")).unwrap();

        // 1. Peer message handling failed.
        db.execute_batch("CREATE TRIGGER fail_recv BEFORE INSERT ON messages BEGIN SELECT RAISE(FAIL,'recv'); END")
            .unwrap();
        send_raw_frame(
            &ts_addr,
            &json!({
                "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": ts_peer.address,
                "session_id": thread_id, "message": { "role": "user", "content": "fail recv" }
            }),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        worker.ok("drain", json!({})).await;
        db.execute_batch("DROP TRIGGER fail_recv").unwrap();

        // 2. Inbound state update failed.
        send_raw_frame(
            &ts_addr,
            &json!({
                "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": ts_peer.address,
                "session_id": thread_id, "message": { "role": "user", "content": "for sync fail" }
            }),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        worker.ok("drain", json!({})).await;
        let t_sub = worker.ok("submissions", json!({})).await;
        let t_cid = t_sub[0]["inputId"].as_str().unwrap().to_owned();
        let nid = random_uuid();
        worker
            .ok(
                "host",
                json!({
                    "inputs": {
                        "latest": { "id": nid, "clientId": t_cid },
                        "consumed": [{ "id": nid, "clientId": t_cid }],
                        "lost": [], "withdrawn": []
                    }
                }),
            )
            .await;
        db.execute_batch(
            "CREATE TRIGGER fail_sync BEFORE UPDATE ON messages WHEN NEW.awaiting_input=0 BEGIN SELECT RAISE(FAIL,'sync'); END",
        )
        .unwrap();
        worker.ok("updateRuntime", json!({ "status": "idle", "mode": "prompting" })).await;
        db.execute_batch("DROP TRIGGER fail_sync").unwrap();

        // 3. Idle expiry failed (outgoing subscription only expires on timer, never flushed).
        db.execute(
            "INSERT INTO idle_requests VALUES (?,?,?,?,?,'waiting',?)",
            params![random_uuid(), peer_id, ts_peer.address, peer_start, "out", js::now_ms() + 80],
        )
        .unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_exp BEFORE UPDATE ON idle_requests WHEN NEW.status='expired' BEGIN SELECT RAISE(FAIL,'exp'); END",
        )
        .unwrap();
        worker.ok("setPolicy", json!({ "policy": "default" })).await;
        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
        worker.ok("drain", json!({})).await;
        db.execute_batch("DROP TRIGGER fail_exp").unwrap();

        worker.ok("close", json!({})).await;
        let ts_stderr = worker.stderr_text();
        worker.exit().await;
        ts_peer.close().await.unwrap();

        let expected =
            "Peer message handling failed; inspect bridge status.\nInbound state update failed.\nIdle expiry failed.\n";
        assert_eq!(rust_stderr, expected, "Rust stderr mismatch");
        assert_eq!(ts_stderr, expected, "TS stderr mismatch");
        assert_eq!(rust_stderr, ts_stderr, "Rust vs TS stderr mismatch");
    });
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn two_way_oracle_start_with_preexisting_rows_and_oldest_db() {
    run(async {
        let root = temporary("asb-oracle-preexisting-");
        let root_str = text(root.path());
        let mut worker = TsWorker::start(&root_str).await;
        let peer_pid = std::os::unix::process::parent_id();
        let peer_start = process_start(peer_pid).await.unwrap();

        // Part A: pre-existing pending, submitting, held, accepted (with and without checkpoint),
        // and outgoing held rows across agy, mcode, and desktop.
        for (idx, (transport, entrypoint)) in
            [("agy", "agy-asb-bridge"), ("mcode", "mcode-asb-bridge"), ("desktop", "codex-asb-bridge")]
                .iter()
                .enumerate()
        {
            let case_dir = format!("{root_str}/case-{idx}");
            let rust_root = format!("{case_dir}/r");
            let ts_root = format!("{case_dir}/t");
            for side in [&rust_root, &ts_root] {
                make_dir(&format!("{side}/cfg/sessions"));
                make_dir(&format!("{side}/st"));
                make_dir(&format!("{side}/sock"));
                make_dir(&format!("{side}/work"));
                make_dir(&format!("{side}/run"));
            }
            let thread_id = random_uuid();
            let peer_id = random_uuid();
            let rust_frames = Frames::default();
            let ts_frames = Frames::default();
            let rust_peer =
                inbox(&format!("{rust_root}/sock"), collect(&rust_frames), Some(&format!("{peer_pid}.sock")), None)
                    .unwrap();
            let ts_peer =
                inbox(&format!("{ts_root}/sock"), collect(&ts_frames), Some(&format!("{peer_pid}.sock")), None)
                    .unwrap();
            let rust_peer_path = socket_path(&rust_peer.address).unwrap();
            let ts_peer_path = socket_path(&ts_peer.address).unwrap();
            for (side, ppath) in [(&rust_root, &rust_peer_path), (&ts_root, &ts_peer_path)] {
                write(
                    &format!("{side}/cfg/sessions/{peer_pid}.json"),
                    &json!({
                        "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": ppath,
                        "cwd": format!("{side}/work"), "peerProtocol": 1, "peerFeatures": ["notify_idle"],
                        "procStart": peer_start
                    }),
                );
            }

            // Seed identical pre-existing DBs by opening a temporary Bridge, inserting the rows, then closing.
            let seed_ids: Vec<String> = (0..6).map(|_| random_uuid()).collect();
            let future = js::now_ms() + 600_000;
            for (side, paddr) in [(&rust_root, &rust_peer.address), (&ts_root, &ts_peer.address)] {
                let db_path = format!("{side}/st/{thread_id}.sqlite");
                let tmp_host = OracleHost::new(entrypoint, transport, "codex");
                let tmp = Bridge::new(
                    &thread_id,
                    &format!("{side}/cfg"),
                    &format!("{side}/st"),
                    &format!("{side}/u.sock"),
                    tmp_host,
                )
                .unwrap();
                tmp.close().await.unwrap();
                let db = Connection::open(&db_path).unwrap();
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start,kind,awaiting_input,desktop_input_id,expires_at) \
                     VALUES (?,?,'in','pre pending','pending',?,?,'message',0,NULL,NULL)",
                    params![seed_ids[0], peer_id, paddr, peer_start],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start,kind,awaiting_input,desktop_input_id,expires_at) \
                     VALUES (?,?,'in','pre submitting','submitting',?,?,'message',1,?,NULL)",
                    params![seed_ids[1], peer_id, paddr, peer_start, seed_ids[1]],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start,kind,awaiting_input,desktop_input_id,expires_at) \
                     VALUES (?,?,'in','pre held','held',?,?,'message',0,NULL,?)",
                    params![seed_ids[2], peer_id, paddr, peer_start, future],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start,kind,awaiting_input,desktop_input_id,expires_at) \
                     VALUES (?,?,'in','pre accepted checkpoint','accepted',?,?,'message',1,?,?)",
                    params![seed_ids[3], peer_id, paddr, peer_start, seed_ids[3], future],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start,kind,awaiting_input,desktop_input_id,expires_at) \
                     VALUES (?,?,'in','pre accepted no checkpoint','accepted',?,?,'message',1,?,NULL)",
                    params![seed_ids[4], peer_id, paddr, peer_start, seed_ids[4]],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start,kind,awaiting_input) \
                     VALUES (?,?,'out','pre outgoing held','held',?,?,'message',0)",
                    params![seed_ids[5], peer_id, paddr, peer_start],
                )
                .unwrap();
            }

            let rust_host = OracleHost::new(entrypoint, transport, "codex");
            let rust_env = env(&[
                ("HOME", &rust_root),
                ("CODEX_HOME", &format!("{rust_root}/.codex")),
                ("XDG_RUNTIME_DIR", &format!("{rust_root}/run")),
                ("XDG_STATE_HOME", &format!("{rust_root}/st")),
                ("CLAUDE_CONFIG_DIR", &format!("{rust_root}/cfg")),
            ]);
            let rust_bridge = Bridge::with_env(
                &thread_id,
                &format!("{rust_root}/cfg"),
                &format!("{rust_root}/st"),
                &format!("{rust_root}/u.sock"),
                rust_host.clone(),
                rust_env,
            )
            .unwrap();
            worker
                .ok(
                    "open",
                    json!({
                        "threadId": thread_id, "configDir": format!("{ts_root}/cfg"), "stateDir": format!("{ts_root}/st"),
                        "ipcPath": format!("{ts_root}/u.sock"), "transport": transport, "entrypoint": entrypoint, "remoteAgent": "codex",
                        "env": { "HOME": ts_root, "CODEX_HOME": format!("{ts_root}/.codex"), "XDG_RUNTIME_DIR": format!("{ts_root}/run"),
                            "XDG_STATE_HOME": format!("{ts_root}/st"), "CLAUDE_CONFIG_DIR": format!("{ts_root}/cfg") }
                    }),
                )
                .await;

            let rg = rust_bridge.begin_session(None).unwrap().unwrap();
            rust_bridge.start(&format!("{rust_root}/sock"), &format!("{rust_root}/work"), Some(&rg)).await.unwrap();
            let tg = worker.ok("beginSession", json!({})).await.as_str().unwrap().to_owned();
            let ts_addr = worker
                .ok("start", json!({ "directory": format!("{ts_root}/sock"), "cwd": format!("{ts_root}/work"), "generation": tg }))
                .await["replyAddress"]
                .as_str()
                .unwrap()
                .to_owned();
            let rust_addr = rust_bridge.status().unwrap().to_value()["replyAddress"].as_str().unwrap().to_owned();

            if let Some(fut) = rust_bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
                fut.await;
            }
            worker.ok("updateRuntime", json!({ "status": "idle", "mode": "prompting" })).await;

            let mut fixed = vec![thread_id.clone(), peer_id.clone()];
            fixed.extend(seed_ids.clone());
            let mut r_norm = Normalizer::new(
                fixed.clone(),
                vec![
                    (rust_addr.clone(), "<own-addr>".into()),
                    (socket_path(&rust_addr).unwrap(), "<own-sock>".into()),
                    (rust_peer.address.clone(), "<peer-addr>".into()),
                    (rust_peer_path.clone(), "<peer-sock>".into()),
                    (rust_root.clone(), "<root>".into()),
                ],
            );
            let mut t_norm = Normalizer::new(
                fixed,
                vec![
                    (ts_addr.clone(), "<own-addr>".into()),
                    (socket_path(&ts_addr).unwrap(), "<own-sock>".into()),
                    (ts_peer.address.clone(), "<peer-addr>".into()),
                    (ts_peer_path.clone(), "<peer-sock>".into()),
                    (ts_root.clone(), "<root>".into()),
                ],
            );

            same(
                &r_norm.norm_value(&read_registry_row(&format!("{rust_root}/cfg"), std::process::id())),
                &t_norm.norm_value(&read_registry_row(&format!("{ts_root}/cfg"), worker.pid)),
                &format!("preexisting ({transport}) registry row"),
            );
            same(
                &r_norm.norm_value(&rust_bridge.status().unwrap().to_value()),
                &t_norm.norm_value(&worker.ok("status", json!({})).await),
                &format!("preexisting ({transport}) status"),
            );
            let r_subs = rust_host.drain_submissions();
            let t_subs = worker.ok("submissions", json!({})).await.as_array().unwrap().clone();
            same(
                &r_norm.norm_value(&Value::Array(r_subs)),
                &t_norm.norm_value(&Value::Array(t_subs)),
                &format!("preexisting ({transport}) submissions"),
            );

            rust_bridge.close().await.unwrap();
            worker.ok("close", json!({})).await;
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            same(
                &norm_frames(&rust_frames, &mut r_norm),
                &norm_frames(&ts_frames, &mut t_norm),
                &format!("preexisting ({transport}) frames"),
            );
            let r_tables: Value =
                serde_json::to_value(read_all_tables(&format!("{rust_root}/st/{thread_id}.sqlite"))).unwrap();
            let t_tables: Value =
                serde_json::to_value(read_all_tables(&format!("{ts_root}/st/{thread_id}.sqlite"))).unwrap();
            assert_eq!(
                r_norm.norm_value(&r_tables),
                t_norm.norm_value(&t_tables),
                "preexisting ({transport}) SQLite tables"
            );

            rust_peer.close().await.unwrap();
            ts_peer.close().await.unwrap();
        }

        // Part B: oldest DB form (v0 minimal 7-column messages table) with pre-existing rows.
        let v0_dir = format!("{root_str}/v0");
        let rust_root = format!("{v0_dir}/r");
        let ts_root = format!("{v0_dir}/t");
        for side in [&rust_root, &ts_root] {
            make_dir(&format!("{side}/cfg/sessions"));
            make_dir(&format!("{side}/st"));
            make_dir(&format!("{side}/sock"));
            make_dir(&format!("{side}/work"));
            make_dir(&format!("{side}/run"));
        }
        let thread_id = random_uuid();
        let peer_id = random_uuid();
        let rust_frames = Frames::default();
        let ts_frames = Frames::default();
        let rust_peer =
            inbox(&format!("{rust_root}/sock"), collect(&rust_frames), Some(&format!("{peer_pid}.sock")), None)
                .unwrap();
        let ts_peer =
            inbox(&format!("{ts_root}/sock"), collect(&ts_frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
        let rust_peer_path = socket_path(&rust_peer.address).unwrap();
        let ts_peer_path = socket_path(&ts_peer.address).unwrap();
        for (side, ppath) in [(&rust_root, &rust_peer_path), (&ts_root, &ts_peer_path)] {
            write(
                &format!("{side}/cfg/sessions/{peer_pid}.json"),
                &json!({
                    "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": ppath,
                    "cwd": format!("{side}/work"), "peerProtocol": 1, "peerFeatures": ["notify_idle"],
                    "procStart": peer_start
                }),
            );
        }
        let v0_ids: Vec<String> = (0..4).map(|_| random_uuid()).collect();
        for side in [&rust_root, &ts_root] {
            let db = Connection::open(format!("{side}/st/{thread_id}.sqlite")).unwrap();
            db.execute_batch(
                "CREATE TABLE messages (id TEXT PRIMARY KEY, peer_id TEXT, direction TEXT, text TEXT, status TEXT, queue_id TEXT, created_at INTEGER);",
            )
            .unwrap();
            for (id, st) in v0_ids.iter().zip(["pending", "submitting", "held", "accepted"]) {
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,queue_id,created_at) VALUES (?,?,'in',?,?,NULL,1700000000)",
                    params![id, peer_id, format!("v0 {st}"), st],
                )
                .unwrap();
            }
        }
        let rust_host = OracleHost::new("codex-asb-bridge", "desktop", "codex");
        let rust_env = env(&[
            ("HOME", &rust_root),
            ("CODEX_HOME", &format!("{rust_root}/.codex")),
            ("XDG_RUNTIME_DIR", &format!("{rust_root}/run")),
            ("XDG_STATE_HOME", &format!("{rust_root}/st")),
            ("CLAUDE_CONFIG_DIR", &format!("{rust_root}/cfg")),
        ]);
        let rust_bridge = Bridge::with_env(
            &thread_id,
            &format!("{rust_root}/cfg"),
            &format!("{rust_root}/st"),
            &format!("{rust_root}/u.sock"),
            rust_host.clone(),
            rust_env,
        )
        .unwrap();
        worker
            .ok(
                "open",
                json!({
                    "threadId": thread_id, "configDir": format!("{ts_root}/cfg"), "stateDir": format!("{ts_root}/st"),
                    "ipcPath": format!("{ts_root}/u.sock"), "transport": "desktop", "entrypoint": "codex-asb-bridge", "remoteAgent": "codex",
                    "env": { "HOME": ts_root, "CODEX_HOME": format!("{ts_root}/.codex"), "XDG_RUNTIME_DIR": format!("{ts_root}/run"),
                        "XDG_STATE_HOME": format!("{ts_root}/st"), "CLAUDE_CONFIG_DIR": format!("{ts_root}/cfg") }
                }),
            )
            .await;
        let rg = rust_bridge.begin_session(None).unwrap().unwrap();
        rust_bridge.start(&format!("{rust_root}/sock"), &format!("{rust_root}/work"), Some(&rg)).await.unwrap();
        let tg = worker.ok("beginSession", json!({})).await.as_str().unwrap().to_owned();
        let ts_addr = worker
            .ok(
                "start",
                json!({ "directory": format!("{ts_root}/sock"), "cwd": format!("{ts_root}/work"), "generation": tg }),
            )
            .await["replyAddress"]
            .as_str()
            .unwrap()
            .to_owned();
        let rust_addr = rust_bridge.status().unwrap().to_value()["replyAddress"].as_str().unwrap().to_owned();

        // Receive one new message and send one new message on the upgraded v0 DB.
        let in_id = random_uuid();
        send_raw_frame(
            &rust_addr,
            &json!({ "msgV": 1, "type": "user", "msg_id": in_id, "from": rust_peer.address, "session_id": thread_id,
                "message": { "role": "user", "content": "v0 inbound" } }),
        )
        .await;
        send_raw_frame(
            &ts_addr,
            &json!({ "msgV": 1, "type": "user", "msg_id": in_id, "from": ts_peer.address, "session_id": thread_id,
                "message": { "role": "user", "content": "v0 inbound" } }),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        rust_bridge.exclusive(async {}).await;
        worker.ok("drain", json!({})).await;

        let r_send = norm_result(rust_bridge.send_message(&peer_id, Some(&Units::from("v0 outbound")), false).await);
        let t_send = worker
            .call("sendMessage", json!({ "sessionId": peer_id, "text": "v0 outbound", "notifyWhenIdle": false }))
            .await;

        let mut fixed = vec![thread_id.clone(), peer_id.clone(), in_id];
        fixed.extend(v0_ids);
        let mut r_norm = Normalizer::new(
            fixed.clone(),
            vec![
                (rust_addr.clone(), "<own-addr>".into()),
                (socket_path(&rust_addr).unwrap(), "<own-sock>".into()),
                (rust_peer.address.clone(), "<peer-addr>".into()),
                (rust_peer_path.clone(), "<peer-sock>".into()),
                (rust_root.clone(), "<root>".into()),
            ],
        );
        let mut t_norm = Normalizer::new(
            fixed,
            vec![
                (ts_addr.clone(), "<own-addr>".into()),
                (socket_path(&ts_addr).unwrap(), "<own-sock>".into()),
                (ts_peer.address.clone(), "<peer-addr>".into()),
                (ts_peer_path.clone(), "<peer-sock>".into()),
                (ts_root.clone(), "<root>".into()),
            ],
        );
        let read_hop = |p: &str| -> Option<String> {
            Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .ok()?
                .query_row("SELECT hop_token FROM runtime WHERE singleton=1", [], |r| r.get(0))
                .ok()
                .flatten()
        };
        r_norm.set_own_hop(read_hop(&format!("{rust_root}/st/{thread_id}.sqlite")));
        t_norm.set_own_hop(read_hop(&format!("{ts_root}/st/{thread_id}.sqlite")));

        assert_eq!(r_norm.norm_value(&r_send), t_norm.norm_value(&t_send), "v0 sendMessage");
        same(
            &r_norm.norm_value(&rust_bridge.status().unwrap().to_value()),
            &t_norm.norm_value(&worker.ok("status", json!({})).await),
            "v0 status",
        );
        rust_bridge.close().await.unwrap();
        worker.ok("close", json!({})).await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        same(&norm_frames(&rust_frames, &mut r_norm), &norm_frames(&ts_frames, &mut t_norm), "v0 frames");
        let r_tables: Value =
            serde_json::to_value(read_all_tables(&format!("{rust_root}/st/{thread_id}.sqlite"))).unwrap();
        let t_tables: Value =
            serde_json::to_value(read_all_tables(&format!("{ts_root}/st/{thread_id}.sqlite"))).unwrap();
        assert_eq!(r_norm.norm_value(&r_tables), t_norm.norm_value(&t_tables), "v0 SQLite tables");

        rust_peer.close().await.unwrap();
        ts_peer.close().await.unwrap();
        worker.exit().await;
    });
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn two_way_oracle_close_during_slow_send_and_calls_during_close() {
    run(async {
        let root = temporary("asb-oracle-close-race-");
        let root_str = text(root.path());
        let rust_root = format!("{root_str}/r");
        let ts_root = format!("{root_str}/t");
        for side in [&rust_root, &ts_root] {
            make_dir(&format!("{side}/cfg/sessions"));
            make_dir(&format!("{side}/st"));
            make_dir(&format!("{side}/sock"));
            make_dir(&format!("{side}/work"));
            make_dir(&format!("{side}/run"));
        }
        let thread_id = random_uuid();
        let peer_id = random_uuid();
        let peer_pid = std::os::unix::process::parent_id();
        let peer_start = process_start(peer_pid).await.unwrap();
        let rust_frames = Frames::default();
        let ts_frames = Frames::default();
        let rust_peer =
            inbox(&format!("{rust_root}/sock"), collect(&rust_frames), Some(&format!("{peer_pid}.sock")), None)
                .unwrap();
        let ts_peer =
            inbox(&format!("{ts_root}/sock"), collect(&ts_frames), Some(&format!("{peer_pid}.sock")), None).unwrap();
        let rust_peer_path = socket_path(&rust_peer.address).unwrap();
        let ts_peer_path = socket_path(&ts_peer.address).unwrap();
        for (side, ppath) in [(&rust_root, &rust_peer_path), (&ts_root, &ts_peer_path)] {
            write(
                &format!("{side}/cfg/sessions/{peer_pid}.json"),
                &json!({
                    "pid": peer_pid, "sessionId": peer_id, "messagingSocketPath": ppath,
                    "cwd": format!("{side}/work"), "peerProtocol": 1, "peerFeatures": ["notify_idle"],
                    "procStart": peer_start
                }),
            );
        }

        let rust_host = OracleHost::new("codex-asb-bridge", "desktop", "codex");
        let rust_env = env(&[
            ("HOME", &rust_root),
            ("CODEX_HOME", &format!("{rust_root}/.codex")),
            ("XDG_RUNTIME_DIR", &format!("{rust_root}/run")),
            ("XDG_STATE_HOME", &format!("{rust_root}/st")),
            ("CLAUDE_CONFIG_DIR", &format!("{rust_root}/cfg")),
        ]);
        let rust_bridge = Bridge::with_env(
            &thread_id,
            &format!("{rust_root}/cfg"),
            &format!("{rust_root}/st"),
            &format!("{rust_root}/u.sock"),
            rust_host.clone(),
            rust_env,
        )
        .unwrap();
        let rg = rust_bridge.begin_session(None).unwrap().unwrap();
        rust_bridge.start(&format!("{rust_root}/sock"), &format!("{rust_root}/work"), Some(&rg)).await.unwrap();
        let rust_addr = rust_bridge.status().unwrap().to_value()["replyAddress"].as_str().unwrap().to_owned();

        let mut worker = TsWorker::start(&root_str).await;
        worker
            .ok(
                "open",
                json!({
                    "threadId": thread_id, "configDir": format!("{ts_root}/cfg"), "stateDir": format!("{ts_root}/st"),
                    "ipcPath": format!("{ts_root}/u.sock"), "transport": "desktop", "entrypoint": "codex-asb-bridge", "remoteAgent": "codex",
                    "env": { "HOME": ts_root, "CODEX_HOME": format!("{ts_root}/.codex"), "XDG_RUNTIME_DIR": format!("{ts_root}/run"),
                        "XDG_STATE_HOME": format!("{ts_root}/st"), "CLAUDE_CONFIG_DIR": format!("{ts_root}/cfg") }
                }),
            )
            .await;
        let tg = worker.ok("beginSession", json!({})).await.as_str().unwrap().to_owned();
        let ts_addr = worker
            .ok(
                "start",
                json!({ "directory": format!("{ts_root}/sock"), "cwd": format!("{ts_root}/work"), "generation": tg }),
            )
            .await["replyAddress"]
            .as_str()
            .unwrap()
            .to_owned();

        // Slow inputs() on both sides so close() arrives while send_message is awaiting inputs().
        rust_host.0.borrow_mut().inputs_delay_ms = 120;
        worker.ok("host", json!({ "inputsDelayMs": 120 })).await;

        let rb1 = rust_bridge.clone();
        let pid1 = peer_id.clone();
        let r_slow_send = tokio::task::spawn_local(async move {
            norm_result(rb1.send_message(&pid1, Some(&Units::from("slow send")), false).await)
        });
        worker
            .spawn_cmd(
                "slow_send",
                "sendMessage",
                json!({ "sessionId": peer_id, "text": "slow send", "notifyWhenIdle": false }),
            )
            .await;

        // Queue a second send behind slow_send before close() starts so both sides run it after withdraw() and before db.close().
        let rb_queued = rust_bridge.clone();
        let pid_q = peer_id.clone();
        let r_queued_send = tokio::task::spawn_local(async move {
            norm_result(rb_queued.send_message(&pid_q, Some(&Units::from("queued before close")), false).await)
        });
        worker
            .spawn_cmd(
                "queued_send",
                "sendMessage",
                json!({ "sessionId": peer_id, "text": "queued before close", "notifyWhenIdle": false }),
            )
            .await;

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        // Start close() while slow send is mid-inputs().
        let rb_close = rust_bridge.clone();
        let r_close = tokio::task::spawn_local(async move { rb_close.close().await });
        worker.spawn_cmd("close", "close", json!({})).await;

        tokio::time::sleep(std::time::Duration::from_millis(15)).await;

        // Fire calls while close() is in progress (closing == true).
        let rb_pol = rust_bridge.clone();
        let r_during_pol = tokio::task::spawn_local(async move { rb_pol.set_policy(Policy::Hold).await });
        worker.spawn_cmd("during_pol", "setPolicy", json!({ "policy": "hold" })).await;

        let rb_send2 = rust_bridge.clone();
        let pid2 = peer_id.clone();
        let r_during_send = tokio::task::spawn_local(async move {
            norm_result(rb_send2.send_message(&pid2, Some(&Units::from("during close")), false).await)
        });
        worker
            .spawn_cmd(
                "during_send",
                "sendMessage",
                json!({ "sessionId": peer_id, "text": "during close", "notifyWhenIdle": false }),
            )
            .await;

        let r_during_rt = rust_bridge.update_runtime(&Runtime::new("busy", "bypass"), false);
        let t_during_rt = worker.call("updateRuntime", json!({ "status": "busy", "mode": "bypass" })).await;
        assert_eq!(r_during_rt.is_ok(), t_during_rt["ok"] == true, "updateRuntime during close ok");
        if let Ok(Some(fut)) = r_during_rt {
            fut.await;
        }

        // Collect all results on both sides.
        let r_slow_res = r_slow_send.await.unwrap();
        let t_slow_res = worker.await_cmd("slow_send").await;
        let r_queued_res = r_queued_send.await.unwrap();
        let t_queued_res = worker.await_cmd("queued_send").await;
        let r_close_res = r_close.await.unwrap();
        let t_close_res = worker.await_cmd("close").await;
        let r_pol_res = r_during_pol.await.unwrap();
        let t_pol_res = worker.await_cmd("during_pol").await;
        let r_send2_res = r_during_send.await.unwrap();
        let t_send2_res = worker.await_cmd("during_send").await;

        let mut r_norm = Normalizer::new(
            vec![thread_id.clone(), peer_id.clone()],
            vec![
                (rust_addr.clone(), "<own-addr>".into()),
                (socket_path(&rust_addr).unwrap(), "<own-sock>".into()),
                (rust_peer.address.clone(), "<peer-addr>".into()),
                (rust_peer_path.clone(), "<peer-sock>".into()),
                (rust_root.clone(), "<root>".into()),
            ],
        );
        let mut t_norm = Normalizer::new(
            vec![thread_id.clone(), peer_id.clone()],
            vec![
                (ts_addr.clone(), "<own-addr>".into()),
                (socket_path(&ts_addr).unwrap(), "<own-sock>".into()),
                (ts_peer.address.clone(), "<peer-addr>".into()),
                (ts_peer_path.clone(), "<peer-sock>".into()),
                (ts_root.clone(), "<root>".into()),
            ],
        );
        let read_hop = |p: &str| -> Option<String> {
            Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .ok()?
                .query_row("SELECT hop_token FROM runtime WHERE singleton=1", [], |r| r.get(0))
                .ok()
                .flatten()
        };
        r_norm.set_own_hop(read_hop(&format!("{rust_root}/st/{thread_id}.sqlite")));
        t_norm.set_own_hop(read_hop(&format!("{ts_root}/st/{thread_id}.sqlite")));

        assert_eq!(r_close_res.is_ok(), t_close_res["ok"] == true, "close during slow send ok");
        assert_eq!(r_norm.norm_value(&r_slow_res), t_norm.norm_value(&t_slow_res), "slow send result");
        assert_eq!(r_norm.norm_value(&r_queued_res), t_norm.norm_value(&t_queued_res), "queued send before close");
        assert_eq!(
            r_pol_res.as_ref().err().map(ToString::to_string),
            t_pol_res["error"].as_str().map(str::to_owned),
            "setPolicy during close"
        );
        // A sendMessage queued after close() is already waiting on the serial queue fails cleanly on both sides
        // without sending or mutating state (Rust closes the DB before polling the later waiter; JS runs
        // withdraw()'s await-undefined microtasks first and hits receiverError).
        assert_eq!(r_send2_res["ok"], false, "Rust sendMessage during close must fail");
        assert_eq!(t_send2_res["ok"], false, "TS sendMessage during close must fail");
        assert_eq!(r_send2_res["refused"], false);
        assert_eq!(t_send2_res["refused"], false);
        assert_eq!(r_send2_res["error"], "Cannot use a closed database");
        assert_eq!(t_send2_res["error"], asb_bridge::host::CODEX_RECEIVER_ERROR);

        // Post-close calls match closed-DB error.
        assert_eq!(
            rust_bridge.status().unwrap_err().to_string(),
            worker.call("status", json!({})).await["error"].as_str().unwrap(),
            "status after close"
        );
        assert!(
            !Path::new(&format!("{rust_root}/cfg/sessions/{}.json", std::process::id())).exists(),
            "Rust registry row left after close"
        );
        assert!(
            !Path::new(&format!("{ts_root}/cfg/sessions/{}.json", worker.pid)).exists(),
            "TS registry row left after close"
        );

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        same(&norm_frames(&rust_frames, &mut r_norm), &norm_frames(&ts_frames, &mut t_norm), "close-race frames");
        let r_tables: Value =
            serde_json::to_value(read_all_tables(&format!("{rust_root}/st/{thread_id}.sqlite"))).unwrap();
        let t_tables: Value =
            serde_json::to_value(read_all_tables(&format!("{ts_root}/st/{thread_id}.sqlite"))).unwrap();
        assert_eq!(r_norm.norm_value(&r_tables), t_norm.norm_value(&t_tables), "close-race SQLite tables");

        rust_peer.close().await.unwrap();
        ts_peer.close().await.unwrap();
        worker.exit().await;
    });
}
