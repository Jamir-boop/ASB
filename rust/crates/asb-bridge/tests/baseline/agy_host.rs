//! Port of `bridge/test/agy.test.ts` (all 50 tests, including commit f7429168)
//! and `bridge/test/agy-reregister.test.ts` (both tests).

use asb_bridge::terminal_host::screen::{PromptLayout, Provider, prompt_layout, prompt_zone, same_above_tail};

const MCODE_BORDER: &str = "   ───────────────────────────────────────────────────────────────────";

fn mcode_empty() -> String {
    [
        "case output",
        "   Start · @ file or Plugin · / autocomplete",
        MCODE_BORDER,
        " ›  Ask Mcode to do anything",
        MCODE_BORDER,
        "",
        " ~/proj │ Auto │ ✦ M3.1-Flash · Effort default │ Context 512K",
    ]
    .join("\n")
}

fn mcode_hi() -> String {
    ["case output", "   Prompt · Enter send · Shift+Enter newline", MCODE_BORDER, " ›  hi", MCODE_BORDER].join("\n")
}

fn mcode_long(tail: &str) -> String {
    [
        "case output",
        "   Long draft · Ctrl+G edit · Enter send",
        "   ─── ↑ 48 more ─────────────────────",
        &format!(" ›  {tail}"),
        &format!("    {tail}"),
        "   ─────────────────────────────",
    ]
    .join("\n")
}

fn agy_screen(text: &str, tail: &str) -> String {
    let lines = text
        .split('\n')
        .enumerate()
        .map(|(i, line)| format!("│ {} {line}   │", if i == 0 { "›" } else { " " }))
        .collect::<Vec<_>>()
        .join("\n");
    format!("case output\n╭───────────╮\n{lines}\n╰───────────╯\n{tail}")
}

// ---------- Cross-platform pure screen tests ----------

#[test]
fn the_mcp_permission_dialog_is_not_an_idle_prompt_with_one_or_two_borders() {
    let title = "Antigravity CLI\nASB Bridge MCP tool: list_sessions";
    let border = "──────────────────────────────";
    let options = "Allow calling this tool?\n> 1. Yes, allow tool call\n  2. Yes, allow this tool always\n  3. Yes, allow all tools from this server\n  4. No, deny tool call";
    let hint = "↑/↓ Navigate · tab Amend";
    assert_eq!(prompt_zone(&[title, border, options, hint].join("\n"), Provider::Agy), None);
    assert_eq!(prompt_zone(&[title, border, options, border, hint].join("\n"), Provider::Agy), None);
    assert_eq!(
        prompt_zone(&format!("{title}\n{border}\n{options}\n{hint}\n{}", agy_screen("", "")), Provider::Agy),
        None
    );
}

#[test]
fn mcode_screen_rules_placeholder_hint_and_counted_border() {
    let empty = mcode_empty();
    let hi = mcode_hi();
    let long = mcode_long("word word word");
    assert_eq!(prompt_zone(&empty, Provider::Mcode), Some(vec![String::new()]));
    assert_eq!(
        prompt_layout(&empty, Provider::Mcode),
        PromptLayout { zone: Some(vec![String::new()]), above: "case output".into() }
    );
    assert_eq!(
        prompt_layout(&hi, Provider::Mcode),
        PromptLayout { zone: Some(vec!["hi".into()]), above: "case output".into() }
    );
    assert_eq!(
        prompt_layout(&long, Provider::Mcode),
        PromptLayout {
            zone: Some(vec!["↑ 48 more lines".into(), "word word word".into(), "word word word".into()]),
            above: "case output".into(),
        }
    );
}

#[test]
fn agy_reads_the_mcode_screens_as_before() {
    let empty = mcode_empty();
    let hi = mcode_hi();
    let long = mcode_long("word word word");
    assert_eq!(
        prompt_layout(&empty, Provider::Agy),
        PromptLayout {
            zone: Some(vec!["Ask Mcode to do anything".into()]),
            above: "case output\n   Start · @ file or Plugin · / autocomplete".into(),
        }
    );
    assert_eq!(
        prompt_layout(&hi, Provider::Agy),
        PromptLayout {
            zone: Some(vec!["hi".into()]),
            above: "case output\n   Prompt · Enter send · Shift+Enter newline".into(),
        }
    );
    assert_eq!(prompt_layout(&long, Provider::Agy), PromptLayout { zone: None, above: long });
}

#[test]
fn typing_that_scrolls_a_full_screen_up_keeps_last_lines_above_prompt_new_turn_changes_them() {
    let before =
        ["old line 1", "old line 2", "answer A", "answer B", "answer C", "answer D", "answer E", "answer F"].join("\n");
    let lines: Vec<&str> = before.split('\n').collect();
    assert!(same_above_tail(&before, &lines[1..].join("\n")));
    assert!(same_above_tail(&before, &lines[2..].join("\n")));
    assert!(!same_above_tail(&before, &format!("{before}\n> a new user turn")));
    assert!(!same_above_tail(&before, &format!("{}\n⣾ Generating...", lines[1..].join("\n"))));
    assert!(same_above_tail("", ""));
    assert!(!same_above_tail("one", ""));
}

// ---------- Unix tests (mailbox, sockets, Bridge, kitty host, agy binding, reregister) ----------

#[cfg(unix)]
mod unix_agy {
    use super::*;

    use std::cell::{Cell, RefCell};
    use std::fs;
    use std::io;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::rc::Rc;
    use std::time::{Duration, UNIX_EPOCH};

    use asb_bridge::agy::{AgyBindConfig, AgyBinding, check_agy_caller};
    use asb_bridge::bridge::{Bridge, Policy};
    use asb_bridge::host::{AgyQueue, Delivery, DeliveryError, Host as _, Input, LocalFuture, Runtime, WithdrawnInput};
    use asb_bridge::peer::{RegisterIdentity, SendOptions, find_peer, inbox, peers, register, send_frames};
    use asb_bridge::terminal_host::{
        AGY_RECEIVER_ERROR, CLAIM_MS, PROOF_MS, TerminalHost, TerminalHostConfig, WithdrawnReason, agy_runtime,
    };
    use asb_core::agy::mailbox::{
        AGY_MAILBOX_TTL_MS, AGY_TEXT_MAX_CHARS, AGY_TEXT_MAX_LINES, StopHook, take_agy_mailbox,
    };
    use asb_core::agy::records::{AgyRecord, AgyState};
    use asb_core::focus::{KittyTarget, ProcessIdentity, agy_process};
    use asb_core::js::{self, Lossless, Units, to_iso_string};
    use asb_core::kitty_paste::typed_as_one;
    use asb_core::path::join;
    use asb_core::platform::{Env, Platform};
    use asb_core::process::random_uuid;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::oneshot;
    use tokio::task::spawn_local;

    use crate::support::run;

    const BODY: &str = "[ASB Bridge peer message from Fixture.]\nNext    line";

    fn meta(id: &str) -> Lossless {
        Lossless::from(json!({ "antigravity.google/root_conversation_id": id }))
    }

    fn identity() -> ProcessIdentity {
        ProcessIdentity { pid: 222, start_ticks: "333".into() }
    }

    fn env_from(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
    }

    fn temp_dir(prefix: &str) -> TempDir {
        let dir = tempfile::Builder::new().prefix(prefix).tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn mcode_paste(zone: &str) -> String {
        ["case output", "   Long draft · Ctrl+G edit · Enter send", MCODE_BORDER, &format!(" ›  {zone}"), MCODE_BORDER]
            .join("\n")
    }

    fn mcode_ask() -> String {
        [
            "   ╭─ Ask ─────────────────────────────────────────────── 1 of 1 ─╮",
            "   │ Synthetic header                                              │",
            "   │ Synthetic: which color?                                       │",
            "   │                                                               │",
            "   │ › 1  Teal                                                     │",
            "   │   2  Amber                                                    │",
            "   │   3  Other…                                                   │",
            "   ├───────────────────────────────────────────────────────────────┤",
            "   │ ↑↓ move · 1-3 select · Enter send · Esc cancel                │",
            "   ╰───────────────────────────────────────────────────────────────╯",
        ]
        .join("\n")
    }

    fn mcode_approval() -> String {
        [
            "   ╭─ ◆ Approval required ───────────────────────────────── Bash ─╮",
            "   │ Run this command?                                             │",
            "   │                                                               │",
            "   │   ls -la                                                      │",
            "   │                                                               │",
            "   │ › 1 Allow for this conversation                               │",
            "   │   2 Always allow matching actions                             │",
            "   │   3 Deny and guide MCode                                      │",
            "   ├───────────────────────────────────────────────────────────────┤",
            "   │ ↑/↓ choose · Enter confirm · Esc deny · Ctrl+C stop           │",
            "   ╰───────────────────────────────────────────────────────────────╯",
        ]
        .join("\n")
    }

    type AfterReadHook = Rc<dyn Fn() -> LocalFuture<'static, ()>>;
    type AfterPasteHook = Rc<dyn Fn()>;
    type OnProofWaitHook = Rc<dyn Fn()>;

    struct Fixture {
        _root: TempDir,
        root_str: String,
        mailbox: String,
        base: String,
        id: String,
        env: Env,
        kitty_delivery: bool,
        listen_on: String,
        provider: Provider,
        time: Rc<Cell<f64>>,
        record: Rc<RefCell<AgyRecord>>,
        calls: Rc<RefCell<Vec<Vec<String>>>>,
        pasted: Rc<RefCell<Vec<String>>>,
        checks: Rc<Cell<usize>>,
        view: Rc<RefCell<String>>,
        after_read: Rc<RefCell<Option<AfterReadHook>>>,
        after_paste: Rc<RefCell<Option<AfterPasteHook>>>,
        on_proof_wait: Rc<RefCell<Option<OnProofWaitHook>>>,
        valid_focus: Rc<Cell<bool>>,
        host: TerminalHost,
    }

    impl Fixture {
        fn new(kitty_delivery: bool, listen_on: &str, provider: Provider) -> Self {
            let root = temp_dir("asb-agy-");
            let root_str = root.path().to_str().unwrap().to_owned();
            let mailbox = join(&[&root_str, "asb-agy-mailbox"]);
            let id = random_uuid();
            let base = join(&[&mailbox, &id]);
            let config = join(&[&root_str, "claude"]);
            let env = env_from(&[
                ("HOME", &root_str),
                ("XDG_RUNTIME_DIR", &root_str),
                ("XDG_STATE_HOME", &root_str),
                ("CLAUDE_CONFIG_DIR", &config),
            ]);
            let now = js::now_ms() as f64;
            let time = Rc::new(Cell::new(now));
            let has_kitty = kitty_delivery && listen_on.starts_with("unix:");
            let record = Rc::new(RefCell::new(AgyRecord {
                conversation_id: id.clone(),
                workspace: root_str.clone(),
                state: AgyState::Idle,
                state_at_ms: now - 2_000.0,
                created_at_ms: now - 3_000.0,
                process: Some(identity()),
                kitty_window_id: has_kitty.then(|| "2".into()),
                kitty_pid: has_kitty.then(|| "3".into()),
                kitty_listen_on: has_kitty.then(|| listen_on.into()),
                background: false,
                transcript_mtime_path: None,
                event: Some("SessionStart".into()),
                parent_conversation_id: None,
                agent_name: None,
            }));
            let calls = Rc::new(RefCell::new(Vec::new()));
            let pasted = Rc::new(RefCell::new(Vec::new()));
            let checks = Rc::new(Cell::new(0));
            let view = Rc::new(RefCell::new(agy_screen("", "")));
            let after_read: Rc<RefCell<Option<AfterReadHook>>> = Rc::new(RefCell::new(None));
            let after_paste: Rc<RefCell<Option<AfterPasteHook>>> = Rc::new(RefCell::new(None));
            let on_proof_wait: Rc<RefCell<Option<OnProofWaitHook>>> = Rc::new(RefCell::new(None));
            let valid_focus = Rc::new(Cell::new(true));

            let host = Self::build_host(
                &id,
                &root_str,
                &mailbox,
                kitty_delivery,
                listen_on,
                provider,
                &time,
                &record,
                &calls,
                &pasted,
                &checks,
                &view,
                &after_read,
                &after_paste,
                &on_proof_wait,
                &valid_focus,
            );

            Self {
                _root: root,
                root_str,
                mailbox,
                base,
                id,
                env,
                kitty_delivery,
                listen_on: listen_on.into(),
                provider,
                time,
                record,
                calls,
                pasted,
                checks,
                view,
                after_read,
                after_paste,
                on_proof_wait,
                valid_focus,
                host,
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn build_host(
            id: &str,
            root_str: &str,
            mailbox: &str,
            kitty_delivery: bool,
            listen_on: &str,
            provider: Provider,
            time: &Rc<Cell<f64>>,
            record: &Rc<RefCell<AgyRecord>>,
            calls: &Rc<RefCell<Vec<Vec<String>>>>,
            pasted: &Rc<RefCell<Vec<String>>>,
            checks: &Rc<Cell<usize>>,
            view: &Rc<RefCell<String>>,
            after_read: &Rc<RefCell<Option<AfterReadHook>>>,
            after_paste: &Rc<RefCell<Option<AfterPasteHook>>>,
            on_proof_wait: &Rc<RefCell<Option<OnProofWaitHook>>>,
            valid_focus: &Rc<Cell<bool>>,
        ) -> TerminalHost {
            let rec_r = Rc::clone(record);
            let checks_f = Rc::clone(checks);
            let valid_f = Rc::clone(valid_focus);
            let listen_f = listen_on.to_owned();
            let calls_e = Rc::clone(calls);
            let pasted_e = Rc::clone(pasted);
            let after_read_e = Rc::clone(after_read);
            let view_e = Rc::clone(view);
            let time_w = Rc::clone(time);
            let pasted_w = Rc::clone(pasted);
            let calls_w = Rc::clone(calls);
            let view_w = Rc::clone(view);
            let after_paste_w = Rc::clone(after_paste);
            let on_proof_w = Rc::clone(on_proof_wait);
            let time_now = Rc::clone(time);

            TerminalHost::new(TerminalHostConfig {
                id: id.to_owned(),
                pid: std::process::id(),
                state_dir: Some(root_str.to_owned()),
                mailbox: Some(mailbox.to_owned()),
                read: Rc::new(move || {
                    let r = rec_r.borrow().clone();
                    Box::pin(async move { Ok(Some(r)) })
                }),
                kitty_delivery,
                focus: Rc::new(move |_| {
                    checks_f.set(checks_f.get() + 1);
                    let ok = valid_f.get();
                    let lo = listen_f.clone();
                    Box::pin(async move { ok.then(|| KittyTarget { listen_on: lo, window_id: "2".into() }) })
                }),
                exec: Rc::new(move |args, input| {
                    let is_get_text = args.get(3).map(String::as_str) == Some("get-text");
                    calls_e.borrow_mut().push(args);
                    if let Some(inp) = input {
                        pasted_e.borrow_mut().push(inp);
                    }
                    let hook = if is_get_text { after_read_e.borrow().clone() } else { None };
                    let view_c = Rc::clone(&view_e);
                    Box::pin(async move {
                        if let Some(h) = hook {
                            h().await;
                        }
                        Ok(view_c.borrow().clone())
                    })
                }),
                wait: Rc::new(move |ms| {
                    let time_c = Rc::clone(&time_w);
                    let pasted_c = Rc::clone(&pasted_w);
                    let calls_c = Rc::clone(&calls_w);
                    let view_c = Rc::clone(&view_w);
                    let after_paste_c = Rc::clone(&after_paste_w);
                    let on_proof_c = Rc::clone(&on_proof_w);
                    Box::pin(async move {
                        if ms == 100 {
                            time_c.set(time_c.get() + 100.0);
                            let hook = on_proof_c.borrow().clone();
                            if let Some(h) = hook {
                                h();
                            }
                            return;
                        }
                        if pasted_c.borrow().is_empty() {
                            assert_eq!(ms, 300);
                            time_c.set(time_c.get() + 300.0);
                            return;
                        }
                        let last_is_send =
                            calls_c.borrow().last().and_then(|c| c.get(3)).map(String::as_str) == Some("send-text");
                        let expected = if pasted_c.borrow().len() > 1 && last_is_send { 300 } else { 150 };
                        assert_eq!(ms, expected);
                        time_c.set(time_c.get() + ms as f64);
                        let joined = pasted_c.borrow().join("");
                        view_c.replace(agy_screen(&joined, ""));
                        let hook = after_paste_c.borrow().clone();
                        if let Some(h) = hook {
                            h();
                        }
                    })
                }),
                now: Rc::new(move || time_now.get()),
                provider,
                console_input: None,
            })
        }

        fn make_host(&self) -> TerminalHost {
            Self::build_host(
                &self.id,
                &self.root_str,
                &self.mailbox,
                self.kitty_delivery,
                &self.listen_on,
                self.provider,
                &self.time,
                &self.record,
                &self.calls,
                &self.pasted,
                &self.checks,
                &self.view,
                &self.after_read,
                &self.after_paste,
                &self.on_proof_wait,
                &self.valid_focus,
            )
        }

        fn now(&self) -> f64 {
            self.time.get()
        }

        fn advance(&self, ms: f64) -> f64 {
            let next = self.time.get() + ms;
            self.time.set(next);
            next
        }

        fn set_screen(&self, s: impl Into<String>) {
            self.view.replace(s.into());
        }

        fn update(&self, edit: impl FnOnce(&mut AgyRecord)) -> AgyRecord {
            let mut r = self.record.borrow_mut();
            edit(&mut r);
            r.clone()
        }

        async fn poll(&self) {
            let r = self.record.borrow().clone();
            self.host.poll(Some(r)).await.unwrap();
        }

        fn run_stop(&self) -> Option<String> {
            take_agy_mailbox(&StopHook { conversation_id: &self.id, continuation_active: false }, &self.env)
                .unwrap()
                .map(|u| u.to_string_lossy())
        }

        fn call_actions(&self) -> Vec<String> {
            self.calls.borrow().iter().filter_map(|c| c.get(3).cloned()).collect()
        }

        fn get_text_count(&self) -> usize {
            self.calls.borrow().iter().filter(|c| c.get(3).map(String::as_str) == Some("get-text")).count()
        }

        fn send_key_count(&self) -> usize {
            self.calls.borrow().iter().filter(|c| c.get(3).map(String::as_str) == Some("send-key")).count()
        }

        fn last_arg(&self) -> Option<String> {
            self.calls.borrow().last().and_then(|c| c.last()).cloned()
        }
    }

    async fn deliver_msg(host: &TerminalHost, id: &str, text: &str, named: bool) -> Result<(), DeliveryError> {
        host.deliver(Delivery {
            input_id: id.into(),
            text: text.into(),
            named_message: named,
            agy_queue: None,
            phone: false,
        })
        .await
        .map(drop)
    }

    async fn expect_missing_tail(f: &Fixture, id: &str) {
        assert_eq!(f.send_key_count(), 0);
        let res = f.host.inputs(vec![id.to_owned()]).await.unwrap();
        assert_eq!(
            res.withdrawn,
            vec![WithdrawnInput {
                input: Input { id: id.into(), client_id: Some(id.into()) },
                reason: Some(WithdrawnReason::PasteUnverified.as_str().into()),
            }]
        );
        let log = fs::read_to_string(join(&[&f.root_str, "kitty-verify.log"])).unwrap();
        assert!(log.contains(" tail-missing "), "log was: {log}");
    }

    /// Minimal UDS peer sender mirroring `fixtureSender` in `agy.test.ts`.
    struct FixtureSender {
        socket: String,
        conv_id: String,
        received: Rc<RefCell<String>>,
        stop_tx: Option<oneshot::Sender<()>>,
    }

    impl FixtureSender {
        async fn start(f: &Fixture) -> Self {
            let socket = join(&[&f.root_str, "sender.sock"]);
            let sender_id = random_uuid();
            let listener = UnixListener::bind(&socket).unwrap();
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
            let received = Rc::new(RefCell::new(String::new()));
            let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
            let recv_c = Rc::clone(&received);
            spawn_local(async move {
                loop {
                    tokio::select! {
                        _ = &mut stop_rx => break,
                        res = listener.accept() => {
                            let Ok((mut stream, _)) = res else { break };
                            let r = Rc::clone(&recv_c);
                            spawn_local(async move {
                                let mut buf = Vec::new();
                                let _ = stream.read_to_end(&mut buf).await;
                                r.borrow_mut().push_str(&String::from_utf8_lossy(&buf));
                            });
                        }
                    }
                }
            });
            let config = f.env.get("CLAUDE_CONFIG_DIR").unwrap();
            let sessions = join(&[config, "sessions"]);
            fs::create_dir_all(&sessions).unwrap();
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
            let ppid = rustix::process::getppid().map_or(1, |p| p.as_raw_nonzero().get() as u32);
            fs::write(
                join(&[&sessions, &format!("{ppid}.json")]),
                json!({
                    "pid": ppid,
                    "name": "Fixture",
                    "sessionId": sender_id,
                    "messagingSocketPath": socket,
                    "cwd": f.root_str,
                    "peerProtocol": 1
                })
                .to_string(),
            )
            .unwrap();
            Self { socket, conv_id: f.id.clone(), received, stop_tx: Some(stop_tx) }
        }

        async fn transmit(&self, bridge: &Bridge, text: &str, expected: &str) -> String {
            let id = random_uuid();
            let status = bridge.status().unwrap();
            let reply_addr = match status.get("replyAddress") {
                Some(Lossless::String(u)) => u.to_string_lossy(),
                other => panic!("missing replyAddress: {other:?}"),
            };
            let sock_path = reply_addr.strip_prefix("uds:").unwrap();
            let mut stream = UnixStream::connect(sock_path).await.unwrap();
            let frame = json!({
                "msgV": 1,
                "type": "user",
                "msg_id": id,
                "from": format!("uds:{}", self.socket),
                "session_id": self.conv_id,
                "message": { "role": "user", "content": text }
            });
            stream.write_all(format!("{}\n", js::stringify(&frame)).as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
            drop(stream);

            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if msg_status(bridge, &id).as_deref() == Some(expected) {
                    return id;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(msg_status(bridge, &id).as_deref(), Some(expected));
            id
        }

        async fn wait_receipts(&self, count: usize) -> Vec<Value> {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                let list = self.receipts();
                if list.len() >= count {
                    return list;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            self.receipts()
        }

        fn receipts(&self) -> Vec<Value> {
            self.received
                .borrow()
                .trim()
                .split('\n')
                .filter(|s| !s.is_empty())
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }

        fn close(mut self) {
            if let Some(tx) = self.stop_tx.take() {
                let _ = tx.send(());
            }
        }
    }

    fn msg_status(bridge: &Bridge, id: &str) -> Option<String> {
        let status = bridge.status().ok()?;
        let Lossless::Array(msgs) = status.get("messages")? else { return None };
        msgs.iter().find_map(|row| {
            let rid = match row.get("id") {
                Some(Lossless::String(u)) => u.to_string_lossy(),
                _ => return None,
            };
            if rid != id {
                return None;
            }
            match row.get("status") {
                Some(Lossless::String(u)) => Some(u.to_string_lossy()),
                _ => None,
            }
        })
    }

    fn msg_drop_reason(bridge: &Bridge, id: &str) -> Option<String> {
        let status = bridge.status().ok()?;
        let Lossless::Array(msgs) = status.get("messages")? else { return None };
        msgs.iter().find_map(|row| {
            let rid = match row.get("id") {
                Some(Lossless::String(u)) => u.to_string_lossy(),
                _ => return None,
            };
            if rid != id {
                return None;
            }
            match row.get("drop_reason") {
                Some(Lossless::String(u)) => Some(u.to_string_lossy()),
                _ => None,
            }
        })
    }

    fn unread_count(bridge: &Bridge) -> usize {
        match bridge.status().unwrap().get("unreadCount") {
            Some(Lossless::Number(n)) => *n as usize,
            other => panic!("unexpected unreadCount: {other:?}"),
        }
    }

    // ---------- 1. agy.test.ts:70 ----------

    #[test]
    fn finds_an_agy_ancestor_through_at_most_eight_parents_including_immediate_parent() {
        let make_read = |agy_pid: u32| {
            move |pid: u32, name: &str| -> io::Result<String> {
                if name == "comm" {
                    Ok(if pid == agy_pid { "agy".into() } else { "sh".into() })
                } else {
                    let zeros = vec!["0"; 17].join(" ");
                    Ok(format!("{pid} (test) S {} {zeros} 333 0", pid - 1))
                }
            }
        };
        for depth in [1u32, 8] {
            assert_eq!(
                agy_process(100, make_read(100 - depth)),
                Some(ProcessIdentity { pid: 100 - depth, start_ticks: "333".into() })
            );
        }
        assert_eq!(agy_process(100, make_read(91)), None);
        assert_eq!(agy_process(100, |_, _| Err(io::Error::other("fail"))), None);
    }

    // ---------- 2. agy.test.ts:78 ----------

    #[test]
    fn binds_only_the_newest_matching_hook_record_changes_conversation_and_cleans_only_its_stale_mailbox_files() {
        run(async {
            let f = Fixture::new(false, "", Provider::Agy);
            let former = random_uuid();
            let wrong = random_uuid();
            let a = f.update(|_| {});
            let mut former_rec = a.clone();
            former_rec.conversation_id = former.clone();
            former_rec.state_at_ms = a.state_at_ms - 1.0;
            let mut wrong_rec = a.clone();
            wrong_rec.conversation_id = wrong.clone();
            wrong_rec.process = Some(ProcessIdentity { pid: identity().pid, start_ticks: "different".into() });
            wrong_rec.state_at_ms = a.state_at_ms + 1.0;

            let rows = Rc::new(RefCell::new(vec![a.clone(), former_rec, wrong_rec]));
            let ticks = Rc::new(RefCell::new(identity().start_ticks));
            let mut cfg = AgyBindConfig::new(Some(identity()), f.env.clone(), f.root_str.clone(), Platform::Linux);
            cfg.kitty_delivery = false;
            let rows_r = Rc::clone(&rows);
            cfg.read = Rc::new(move || {
                let r = rows_r.borrow().clone();
                Box::pin(async move { Ok(r) })
            });
            let ticks_r = Rc::clone(&ticks);
            cfg.start_of = Rc::new(move |_| {
                let t = ticks_r.borrow().clone();
                Box::pin(async move { Some(t) })
            });
            let binding = AgyBinding::new(cfg);

            fs::create_dir_all(&f.mailbox).unwrap();
            fs::set_permissions(&f.mailbox, fs::Permissions::from_mode(0o700)).unwrap();
            for cid in [&f.id, &former, &wrong] {
                for suffix in [".msg", ".msg.83", ".msg.old.tmp", ".taken", ".continued"] {
                    let p = join(&[&f.mailbox, &format!("{cid}{suffix}")]);
                    fs::write(&p, "stale").unwrap();
                    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
                }
            }

            binding.tick().await.unwrap();
            let bound = binding.current(Some(&meta(&f.id.to_uppercase()))).unwrap();
            assert_eq!(bound.bridge.status().unwrap().get("transport"), Some(&Lossless::from(Units::from("agy"))));
            let config = f.env.get("CLAUDE_CONFIG_DIR").unwrap();
            let peer_list = peers(config).unwrap();
            assert_eq!(peer_list[0].entrypoint.as_deref(), Some("agy-asb-bridge"));
            assert_eq!(peer_list[0].agy_conversation_id.as_deref(), Some(f.id.as_str()));
            assert!(peer_list[0].name.to_string_lossy().starts_with("agy-"));
            let state_mode = fs::metadata(join(&[&f.root_str, ".local", "state", "asb-bridge", "agy"])).unwrap().mode();
            assert_eq!(state_mode & 0o777, 0o700);
            let remaining = asb_core::folder::read_dir_sorted(&f.mailbox).unwrap();
            assert!(remaining.iter().all(|name| name.starts_with(&wrong)));

            assert!(binding.current(Some(&meta(&wrong))).err().unwrap().to_string().contains("does not match"));
            assert!(check_agy_caller(None, &f.id).unwrap_err().to_string().contains("does not match"));
            assert!(
                check_agy_caller(Some(&Lossless::from(json!({ "conversation_id": f.id }))), &f.id)
                    .unwrap_err()
                    .to_string()
                    .contains("does not match")
            );

            let first = binding.current(Some(&meta(&f.id))).unwrap().bridge;
            if let Some(fut) = first.update_runtime(&Runtime::new("busy", "unknown"), false).unwrap() {
                fut.await;
            }
            let mut next_rec = a.clone();
            next_rec.conversation_id = former.clone();
            next_rec.state_at_ms = a.state_at_ms + 5.0;
            rows.replace(vec![next_rec]);
            binding.tick().await.unwrap();
            assert!(binding.current(Some(&meta(&f.id))).err().unwrap().to_string().contains("does not match"));
            assert_eq!(binding.current(Some(&meta(&former))).unwrap().bridge.thread_id(), former);
            assert_eq!(peers(config).unwrap().into_iter().map(|p| p.session_id).collect::<Vec<_>>(), vec![former]);

            ticks.replace("reused".into());
            assert!(!binding.tick().await.unwrap());
            assert!(peers(config).unwrap().is_empty());
            binding.close().await.unwrap();
        });
    }

    // ---------- 3. agy.test.ts:112 ----------

    #[test]
    fn no_matching_record_for_30_seconds_changes_error_without_stopping_receiver_discovery() {
        run(async {
            let f = Fixture::new(false, "", Provider::Agy);
            let rows: Rc<RefCell<Vec<AgyRecord>>> = Rc::new(RefCell::new(Vec::new()));
            let mut cfg = AgyBindConfig::new(Some(identity()), f.env.clone(), f.root_str.clone(), Platform::Linux);
            cfg.kitty_delivery = false;
            let rows_r = Rc::clone(&rows);
            cfg.read = Rc::new(move || {
                let r = rows_r.borrow().clone();
                Box::pin(async move { Ok(r) })
            });
            cfg.start_of = Rc::new(|_| Box::pin(async { Some("333".into()) }));
            let time_now = Rc::clone(&f.time);
            cfg.now = Rc::new(move || time_now.get());
            let binding = AgyBinding::new(cfg);

            binding.tick().await.unwrap();
            assert!(binding.current(Some(&meta(&f.id))).err().unwrap().to_string().contains("Waiting"));
            f.advance(30_001.0);
            binding.tick().await.unwrap();
            assert!(binding.current(Some(&meta(&f.id))).err().unwrap().to_string().contains("no agy hook record"));
            let config = f.env.get("CLAUDE_CONFIG_DIR").unwrap();
            assert!(peers(config).unwrap().is_empty());

            let now = f.now();
            rows.replace(vec![f.update(|r| r.state_at_ms = now)]);
            binding.tick().await.unwrap();
            let status = binding.current(Some(&meta(&f.id))).unwrap().bridge.status().unwrap();
            assert_eq!(status.get("threadId"), Some(&Lossless::from(Units::from(f.id.as_str()))));
            assert_eq!(status.get("transport"), Some(&Lossless::from(Units::from("agy"))));
            assert!(matches!(status.get("replyAddress"), Some(Lossless::String(_))));
            assert_eq!(
                peers(config).unwrap().into_iter().map(|p| p.session_id).collect::<Vec<_>>(),
                vec![f.id.clone()]
            );
            binding.close().await.unwrap();
        });
    }

    // ---------- 4. agy.test.ts:131 ----------

    #[test]
    fn two_agy_receivers_for_one_conversation_keep_exactly_one_registration_and_clear_receiver_error() {
        run(async {
            let f = Fixture::new(false, "", Provider::Agy);
            let a = f.update(|_| {});
            let mut b = a.clone();
            b.process = Some(ProcessIdentity { pid: 999, start_ticks: "333".into() });
            let mut placeholder =
                Command::new("/bin/sleep").arg("30").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();

            let mut cfg1 = AgyBindConfig::new(Some(identity()), f.env.clone(), f.root_str.clone(), Platform::Linux);
            cfg1.kitty_delivery = false;
            let a_c = a.clone();
            cfg1.read = Rc::new(move || {
                let r = a_c.clone();
                Box::pin(async move { Ok(vec![r]) })
            });
            cfg1.start_of = Rc::new(|_| Box::pin(async { Some("333".into()) }));
            let first = AgyBinding::new(cfg1);

            let mut cfg2 = AgyBindConfig::new(
                Some(ProcessIdentity { pid: 999, start_ticks: "333".into() }),
                f.env.clone(),
                f.root_str.clone(),
                Platform::Linux,
            );
            cfg2.kitty_delivery = false;
            cfg2.pid = placeholder.id();
            let b_c = b.clone();
            cfg2.read = Rc::new(move || {
                let r = b_c.clone();
                Box::pin(async move { Ok(vec![r]) })
            });
            cfg2.start_of = Rc::new(|_| Box::pin(async { Some("333".into()) }));
            let second = AgyBinding::new(cfg2);

            let (r1, r2) = tokio::join!(first.tick(), second.tick());
            r1.unwrap();
            r2.unwrap();
            let first_ok = first.current(Some(&meta(&f.id))).is_ok();
            let second_ok = second.current(Some(&meta(&f.id))).is_ok();
            assert_ne!(first_ok, second_ok, "exactly one must win");
            let (winner, loser) = if first_ok { (&first, &second) } else { (&second, &first) };
            assert_eq!(loser.current(Some(&meta(&f.id))).err().unwrap().to_string(), AGY_RECEIVER_ERROR);
            let config = f.env.get("CLAUDE_CONFIG_DIR").unwrap();
            assert_eq!(peers(config).unwrap().len(), 1);
            let inbox_sess = winner.current(Some(&meta(&f.id))).unwrap().bridge.session().unwrap();
            loser.tick().await.unwrap();
            assert_eq!(winner.current(Some(&meta(&f.id))).unwrap().bridge.session().unwrap(), inbox_sess);

            first.close().await.unwrap();
            second.close().await.unwrap();
            let _ = placeholder.kill();
            let _ = placeholder.wait();
        });
    }

    // ---------- 5. agy.test.ts:180 ----------

    #[test]
    fn a_newer_child_hook_record_and_second_server_leave_root_receiver_and_mailbox_in_place() {
        run(async {
            let f = Fixture::new(false, "", Provider::Agy);
            let sender = FixtureSender::start(&f).await;
            let record = f.update(|r| {
                r.event = Some("PreInvocation".into());
                r.state = AgyState::Working;
            });
            let child_id = random_uuid();
            let mut placeholder =
                Command::new("/bin/sleep").arg("30").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
            let rows = Rc::new(RefCell::new(vec![record.clone()]));
            let make_bind = |pid: u32| {
                let mut cfg = AgyBindConfig::new(Some(identity()), f.env.clone(), f.root_str.clone(), Platform::Linux);
                cfg.kitty_delivery = false;
                cfg.pid = pid;
                let rr = Rc::clone(&rows);
                cfg.read = Rc::new(move || {
                    let v = rr.borrow().clone();
                    Box::pin(async move { Ok(v) })
                });
                cfg.start_of = Rc::new(|_| Box::pin(async { Some("333".into()) }));
                let tn = Rc::clone(&f.time);
                cfg.now = Rc::new(move || tn.get());
                AgyBinding::new(cfg)
            };
            let first = make_bind(std::process::id());
            let second = make_bind(placeholder.id());

            first.tick().await.unwrap();
            let root_bound = first.current(Some(&meta(&f.id))).unwrap();
            let sess = root_bound.bridge.session().unwrap();
            let msg_id = sender.transmit(&root_bound.bridge, BODY, "accepted").await;
            first.tick().await.unwrap();
            second.tick().await.unwrap();
            assert_eq!(second.current(Some(&meta(&f.id))).err().unwrap().to_string(), AGY_RECEIVER_ERROR);

            let mut child_rec = record.clone();
            child_rec.conversation_id = child_id;
            child_rec.parent_conversation_id = Some(f.id.clone());
            child_rec.state_at_ms = f.advance(30_000.0);
            rows.replace(vec![record, child_rec]);
            first.tick().await.unwrap();
            second.tick().await.unwrap();
            assert_eq!(first.current(Some(&meta(&f.id))).unwrap().instance_id, root_bound.instance_id);
            assert_eq!(root_bound.bridge.session().unwrap(), sess);
            assert_eq!(second.current(Some(&meta(&f.id))).err().unwrap().to_string(), AGY_RECEIVER_ERROR);
            let config = f.env.get("CLAUDE_CONFIG_DIR").unwrap();
            let agy_peers: Vec<String> = peers(config)
                .unwrap()
                .into_iter()
                .filter(|p| p.entrypoint.as_deref() == Some("agy-asb-bridge"))
                .map(|p| p.session_id)
                .collect();
            assert_eq!(agy_peers, vec![f.id.clone()]);
            assert_eq!(msg_status(&root_bound.bridge, &msg_id).as_deref(), Some("accepted"));
            assert_eq!(msg_drop_reason(&root_bound.bridge, &msg_id), None);
            assert!(sender.receipts().is_empty());

            first.close().await.unwrap();
            assert_eq!(f.run_stop(), None);
            second.tick().await.unwrap();
            let s2 = second.current(Some(&meta(&f.id))).unwrap().bridge.session().unwrap().unwrap();
            assert_eq!(s2.active, 1);
            assert_eq!(s2.pid, Some(i64::from(placeholder.id())));
            assert!(f.run_stop().unwrap().contains(BODY));
            assert_eq!(f.run_stop(), None);

            first.close().await.unwrap();
            second.close().await.unwrap();
            let _ = placeholder.kill();
            let _ = placeholder.wait();
            sender.close();
        });
    }

    // ---------- 6. agy.test.ts:229 (all 4 scenarios) ----------

    #[test]
    fn a_reregistered_agy_host_proven_unproven_typing_and_expired() {
        run(async {
            for scenario in ["proven", "unproven", "typing", "expired"] {
                let expired = scenario == "expired";
                let prove = scenario == "proven";
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                let sender = FixtureSender::start(&f).await;
                let state_dir = join(&[&f.root_str, "state"]);
                let config = f.env.get("CLAUDE_CONFIG_DIR").unwrap().clone();
                let mut host = f.host.clone();
                let mut bridge =
                    Bridge::with_env(&f.id, &config, &state_dir, "", Rc::new(host.clone()), f.env.clone()).unwrap();

                let close_pair = |h: TerminalHost, b: Bridge| async move {
                    h.close().await.unwrap();
                    if let Some(fut) = b.update_runtime(&agy_runtime(None), false).unwrap() {
                        fut.await;
                    }
                    b.close().await.unwrap();
                };

                bridge.start(&f.root_str, &f.root_str, None).await.unwrap();
                bridge.set_policy(Policy::Hold).await.unwrap();
                let id = sender.transmit(&bridge, BODY, "held").await;
                bridge.set_policy(Policy::Accept).await.unwrap();
                assert_eq!(unread_count(&bridge), 1);
                assert!(f.pasted.borrow().is_empty());
                close_pair(host.clone(), bridge.clone()).await;

                {
                    let db = Connection::open(join(&[&state_dir, &format!("{}.sqlite", f.id)])).unwrap();
                    let row: (String, Option<i64>, Option<String>) = db
                        .query_row("SELECT status,expires_at,drop_reason FROM messages WHERE id=?1", [&id], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                        })
                        .unwrap();
                    assert_eq!(row, ("accepted".into(), Some((f.now() + AGY_MAILBOX_TTL_MS) as i64), None));
                }
                assert_eq!(
                    sender.receipts().iter().map(|r| r["status"].as_str().unwrap()).collect::<Vec<_>>(),
                    vec!["held"]
                );

                f.advance(if expired { AGY_MAILBOX_TTL_MS } else { 5_000.0 });
                host = f.make_host();
                bridge =
                    Bridge::with_env(&f.id, &config, &state_dir, "", Rc::new(host.clone()), f.env.clone()).unwrap();
                bridge.start(&f.root_str, &f.root_str, None).await.unwrap();

                type AfterClose = Rc<RefCell<Option<(Option<String>, usize)>>>;
                let after_close_status: AfterClose = Rc::new(RefCell::new(None));
                if scenario == "typing" {
                    let pasted_c = Rc::clone(&f.pasted);
                    let ar_c = Rc::clone(&f.after_read);
                    let h_c = host.clone();
                    let b_c = bridge.clone();
                    let ac_c = Rc::clone(&after_close_status);
                    let id_c = id.clone();
                    f.after_read.replace(Some(Rc::new(move || {
                        let pasted_c = Rc::clone(&pasted_c);
                        let ar_c = Rc::clone(&ar_c);
                        let h_c = h_c.clone();
                        let b_c = b_c.clone();
                        let ac_c = Rc::clone(&ac_c);
                        let id_c = id_c.clone();
                        Box::pin(async move {
                            if pasted_c.borrow().is_empty() {
                                return;
                            }
                            ar_c.replace(None);
                            h_c.close().await.unwrap();
                            if let Some(fut) = b_c.update_runtime(&agy_runtime(None), false).unwrap() {
                                fut.await;
                            }
                            ac_c.replace(Some((msg_status(&b_c, &id_c), unread_count(&b_c))));
                        })
                    })));
                }

                let r0 = f.update(|_| {});
                host.poll(Some(r0.clone())).await.unwrap();
                if let Some(fut) = bridge.update_runtime(&agy_runtime(Some(&r0)), false).unwrap() {
                    fut.await;
                }
                if scenario == "typing" {
                    assert_eq!(*after_close_status.borrow(), Some((Some("unknown".into()), 0)));
                }
                if prove {
                    let t = f.advance(150.0);
                    let r1 = f.update(|r| {
                        r.event = Some("PreInvocation".into());
                        r.state = AgyState::Working;
                        r.state_at_ms = t;
                    });
                    host.poll(Some(r1.clone())).await.unwrap();
                    if let Some(fut) = bridge.update_runtime(&agy_runtime(Some(&r1)), false).unwrap() {
                        fut.await;
                    }
                }

                if expired {
                    assert!(f.calls.borrow().is_empty());
                    assert_eq!(msg_status(&bridge, &id).as_deref(), Some("dropped"));
                    assert_eq!(msg_drop_reason(&bridge, &id).as_deref(), Some("receiver-closed"));
                    let recs = sender.receipts();
                    assert_eq!(recs.len(), 2);
                    assert_eq!(recs[1]["orig_msg_id"], id);
                    assert_eq!(recs[1]["status"], "dropped");
                    assert_eq!(recs[1]["drop_reason"], "receiver-closed");
                } else {
                    close_pair(host.clone(), bridge.clone()).await;
                    host = f.make_host();
                    bridge =
                        Bridge::with_env(&f.id, &config, &state_dir, "", Rc::new(host.clone()), f.env.clone()).unwrap();
                    bridge.start(&f.root_str, &f.root_str, None).await.unwrap();
                    let state_at_ms = f.now();
                    f.advance(2_000.0);
                    f.set_screen(agy_screen("", ""));
                    let r2 = f.update(|r| {
                        r.event = Some("Stop".into());
                        r.state = AgyState::Done;
                        r.state_at_ms = state_at_ms;
                    });
                    host.poll(Some(r2.clone())).await.unwrap();
                    if let Some(fut) = bridge.update_runtime(&agy_runtime(Some(&r2)), false).unwrap() {
                        fut.await;
                    }
                    assert_eq!(f.pasted.borrow().len(), 1);
                    assert!(f.pasted.borrow()[0].contains(BODY));
                    assert_eq!(f.send_key_count(), if scenario == "typing" { 0 } else { 1 });
                    assert_eq!(msg_status(&bridge, &id).as_deref(), Some(if prove { "accepted" } else { "unknown" }));
                    let pairs: Vec<(String, String)> = sender
                        .receipts()
                        .into_iter()
                        .map(|r| (r["orig_msg_id"].as_str().unwrap().into(), r["status"].as_str().unwrap().into()))
                        .collect();
                    let expected_pairs = if prove {
                        vec![(id.clone(), "held".into()), (id.clone(), "delivered".into())]
                    } else {
                        vec![(id.clone(), "held".into())]
                    };
                    assert_eq!(pairs, expected_pairs);
                }
                assert_eq!(unread_count(&bridge), 0);
                close_pair(host, bridge).await;
                sender.close();
            }
        });
    }

    // ---------- 7. agy.test.ts:303 ----------

    #[test]
    fn maps_runtime_removes_every_prohibited_control_and_refuses_6001_chars_and_61_lines() {
        run(async {
            let f = Fixture::new(false, "", Provider::Agy);
            for state in [AgyState::Idle, AgyState::Done, AgyState::Failed, AgyState::Working, AgyState::Question] {
                let mut rec = f.update(|r| r.state = state);
                let expected = if matches!(state, AgyState::Working | AgyState::Question) { "busy" } else { "idle" };
                assert_eq!(agy_runtime(Some(&rec)), Runtime::new(expected, "unknown"));
                rec.background = true;
                assert_eq!(agy_runtime(Some(&rec)).status, "busy");
            }
            let controls: Vec<u32> = (0u32..160).filter(|&i| (i < 32 && i != 9 && i != 10) || i >= 127).collect();
            assert_eq!(controls.len(), 63);
            let mb = join(&[&f.root_str, "control-mailbox"]);
            fs::create_dir_all(&mb).unwrap();
            fs::set_permissions(&mb, fs::Permissions::from_mode(0o700)).unwrap();
            let conv = random_uuid();
            let rec = AgyRecord {
                conversation_id: conv.clone(),
                workspace: f.root_str.clone(),
                state: AgyState::Idle,
                state_at_ms: (js::now_ms() - 2_000) as f64,
                created_at_ms: 0.0,
                process: Some(identity()),
                kitty_window_id: None,
                kitty_pid: None,
                kitty_listen_on: None,
                background: false,
                transcript_mtime_path: None,
                event: Some("Stop".into()),
                parent_conversation_id: None,
                agent_name: None,
            };
            let rec_r = rec.clone();
            let host = TerminalHost::new(TerminalHostConfig {
                id: conv.clone(),
                pid: std::process::id(),
                state_dir: None,
                mailbox: Some(mb.clone()),
                read: Rc::new(move || {
                    let r = rec_r.clone();
                    Box::pin(async move { Ok(Some(r)) })
                }),
                kitty_delivery: false,
                focus: Rc::new(|_| Box::pin(async { None })),
                exec: Rc::new(|_, _| Box::pin(async { panic!("exec should not be called") })),
                wait: Rc::new(|_| Box::pin(async {})),
                now: TerminalHostConfig::default_now(),
                provider: Provider::Agy,
                console_input: None,
            });
            for code in controls {
                let text = format!("A{}B", char::from_u32(code).unwrap());
                deliver_msg(&host, &random_uuid(), &text, false).await.unwrap();
            }
            host.poll(Some(rec)).await.unwrap();
            let stored: Value =
                serde_json::from_str(&fs::read_to_string(join(&[&mb, &format!("{conv}.msg")])).unwrap()).unwrap();
            assert_eq!(stored["text"], "AB");
            host.close().await.unwrap();

            for text in
                ["a".repeat(AGY_TEXT_MAX_CHARS + 1), vec!["x"; AGY_TEXT_MAX_LINES + 1].join("\n"), "A".repeat(25_000)]
            {
                let err = deliver_msg(&f.host, &random_uuid(), &text, false).await.unwrap_err();
                assert!(matches!(err, DeliveryError::Refused(_)));
            }
            for text in ["a".repeat(6001), vec!["x"; 61].join("\n")] {
                deliver_msg(&f.host, &random_uuid(), &text, false).await.unwrap();
            }
            deliver_msg(&f.host, &random_uuid(), "newline\nand\ttab", false).await.unwrap();
            assert!(f.calls.borrow().is_empty());
            f.host.close().await.unwrap();
        });
    }

    // ---------- 8. agy.test.ts:339 ----------

    #[test]
    fn removes_every_control_but_tab_and_newline_before_typing_with_safe_first_line() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
            deliver_msg(&f.host, &random_uuid(), "tail\x1b[201~\r\nline\u{009b}2\x00end", true).await.unwrap();
            f.poll().await;
            assert_eq!(*f.pasted.borrow(), vec!["tail[201~\nline2end"]);
            f.advance(10_000.0);
            f.host.close().await.unwrap();

            for (input, typed) in [
                ("/exit", "Message:\n/exit"),
                ("!echo hi", "Message:\n!echo hi"),
                ("/help\nline 2", "Message:\n/help\nline 2"),
                ("?x", "Message:\n?x"),
                ("ok /exit", "ok /exit"),
                ("\\slash", "\\slash"),
            ] {
                let g = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                deliver_msg(&g.host, &random_uuid(), input, true).await.unwrap();
                g.poll().await;
                assert_eq!(*g.pasted.borrow(), vec![typed]);
                g.host.close().await.unwrap();
            }
            for input in ["/exit", "!echo hi", "/help\nline 2", "?x"] {
                let g = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                g.host
                    .deliver(Delivery {
                        input_id: random_uuid(),
                        text: input.into(),
                        named_message: true,
                        agy_queue: None,
                        phone: true,
                    })
                    .await
                    .unwrap();
                g.poll().await;
                assert_eq!(*g.pasted.borrow(), vec![input]);
                g.host.close().await.unwrap();
            }
        });
    }

    // ---------- 12. agy.test.ts:408 ----------

    #[test]
    fn mcode_and_agy_wait_for_stop_after_two_hours_of_work() {
        run(async {
            for provider in [Provider::Mcode, Provider::Agy] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", provider);
                let id = random_uuid();
                let marks: Rc<RefCell<Vec<Option<i64>>>> = Rc::new(RefCell::new(Vec::new()));
                if provider == Provider::Mcode {
                    f.set_screen(mcode_empty());
                    let view_c = Rc::clone(&f.view);
                    f.after_paste.replace(Some(Rc::new(move || {
                        view_c.replace(mcode_hi());
                    })));
                }
                f.update(|r| {
                    r.state = AgyState::Working;
                    r.event = Some("PreInvocation".into());
                });
                let created_at = f.now();
                let marks_cb = Rc::clone(&marks);
                f.host
                    .deliver(Delivery {
                        input_id: id.clone(),
                        text: "hi".into(),
                        named_message: true,
                        agy_queue: Some(AgyQueue {
                            created_at: created_at as i64,
                            expires_at: None,
                            checkpoint: Rc::new(move |d| {
                                marks_cb.borrow_mut().push(d);
                                Ok(())
                            }),
                        }),
                        phone: false,
                    })
                    .await
                    .unwrap();
                for _ in 0..10 {
                    f.advance(1_000.0);
                    f.poll().await;
                }
                assert_eq!(*marks.borrow(), vec![Some((created_at + AGY_MAILBOX_TTL_MS) as i64)]);
                f.advance(AGY_MAILBOX_TTL_MS - 10_000.0);
                f.poll().await;
                assert!(f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn.is_empty());
                f.advance(30.0 * 60_000.0);
                f.poll().await;
                assert!(f.pasted.borrow().is_empty());
                f.advance(30.0 * 60_000.0);
                let at = f.now() - 2_000.0;
                let stop_rec = f.update(|r| {
                    r.state = AgyState::Done;
                    r.event = Some("Stop".into());
                    r.state_at_ms = at;
                });
                f.host.poll(Some(stop_rec)).await.unwrap();
                assert_eq!(*f.pasted.borrow(), vec!["hi"]);
                let t = f.advance(150.0);
                let pre = f.update(|r| {
                    r.state = AgyState::Working;
                    r.event = Some("PreInvocation".into());
                    r.state_at_ms = t;
                });
                f.host.poll(Some(pre)).await.unwrap();
                assert_eq!(
                    f.host.inputs(vec![id.clone()]).await.unwrap().consumed,
                    vec![Input { id: id.clone(), client_id: Some(id) }]
                );
                assert_eq!(marks.borrow().last().copied(), Some(None));
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 13. agy.test.ts:440 ----------

    #[test]
    fn a_restored_working_session_cannot_extend_a_message_past_24_hours_from_creation() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Mcode);
            let id = random_uuid();
            let created_at = f.now();
            f.advance(23.0 * AGY_MAILBOX_TTL_MS);
            f.host
                .deliver(Delivery {
                    input_id: id.clone(),
                    text: "hi".into(),
                    named_message: true,
                    agy_queue: Some(AgyQueue {
                        created_at: created_at as i64,
                        expires_at: Some((f.now() + 60_000.0) as i64),
                        checkpoint: Rc::new(|_| Ok(())),
                    }),
                    phone: false,
                })
                .await
                .unwrap();
            f.update(|r| r.state = AgyState::Working);
            f.poll().await;
            f.advance(AGY_MAILBOX_TTL_MS - 1.0);
            f.poll().await;
            assert!(f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn.is_empty());
            f.advance(1.0);
            f.poll().await;
            assert_eq!(
                f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn,
                vec![WithdrawnInput {
                    input: Input { id: id.clone(), client_id: Some(id) },
                    reason: Some("agy-not-at-stop".into()),
                }]
            );
            f.advance(AGY_MAILBOX_TTL_MS);
            f.poll().await;
            assert!(f.pasted.borrow().is_empty());
            f.host.close().await.unwrap();
        });
    }

    // ---------- 14. agy.test.ts:461 ----------

    #[test]
    fn a_missing_record_or_question_does_not_extend_the_hour() {
        run(async {
            for state in [None, Some(AgyState::Question)] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                let id = random_uuid();
                deliver_msg(&f.host, &id, "hi", true).await.unwrap();
                f.advance(AGY_MAILBOX_TTL_MS);
                let rec = state.map(|s| f.update(|r| r.state = s));
                f.host.poll(rec).await.unwrap();
                let expected = if state.is_some() { "agy-not-at-stop" } else { "expired-in-mailbox" };
                assert_eq!(
                    f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn,
                    vec![WithdrawnInput {
                        input: Input { id: id.clone(), client_id: Some(id) },
                        reason: Some(expected.into()),
                    }]
                );
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 15. agy.test.ts:474 ----------

    #[test]
    fn work_extends_published_mailbox_file_and_next_input_without_making_file_replayable() {
        run(async {
            let f = Fixture::new(false, "", Provider::Agy);
            let marks: Rc<RefCell<Vec<Option<i64>>>> = Rc::new(RefCell::new(Vec::new()));
            let id = random_uuid();
            let next = random_uuid();
            let created_at = f.now();
            let marks_cb = Rc::clone(&marks);
            f.host
                .deliver(Delivery {
                    input_id: id.clone(),
                    text: BODY.into(),
                    named_message: true,
                    agy_queue: Some(AgyQueue {
                        created_at: created_at as i64,
                        expires_at: None,
                        checkpoint: Rc::new(move |d| {
                            marks_cb.borrow_mut().push(d);
                            Ok(())
                        }),
                    }),
                    phone: false,
                })
                .await
                .unwrap();
            deliver_msg(&f.host, &next, BODY, true).await.unwrap();
            f.update(|r| r.state = AgyState::Working);
            f.poll().await;
            let file = format!("{}.msg", f.base);
            let mtime = |p: &str| {
                fs::metadata(p).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_millis() as f64
            };
            let initial = mtime(&file);
            f.advance(59_000.0);
            f.poll().await;
            assert_eq!(mtime(&file), initial);
            f.advance(AGY_MAILBOX_TTL_MS - 59_000.0);
            f.poll().await;
            assert!((mtime(&file) - f.now()).abs() <= 1.0);
            assert_eq!(*marks.borrow(), vec![Some((created_at + AGY_MAILBOX_TTL_MS) as i64), None]);
            assert!(f.host.inputs(vec![id, next]).await.unwrap().withdrawn.is_empty());
            f.host.close().await.unwrap();
        });
    }

    // ---------- 16. agy.test.ts:497 ----------

    #[test]
    fn mcode_types_into_empty_prompt_and_verifies_short_text_with_new_hint_and_long_by_tail() {
        run(async {
            let long = "word ".repeat(700).trim_end().to_owned();
            for (text, typed, matched) in [
                ("hi".to_owned(), mcode_hi(), true),
                (long.clone(), mcode_long("word word word"), true),
                (long, mcode_long("word word wrong"), false),
            ] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Mcode);
                let id = random_uuid();
                f.set_screen(mcode_empty());
                let vc = Rc::clone(&f.view);
                f.after_paste.replace(Some(Rc::new(move || {
                    vc.replace(typed.clone());
                })));
                deliver_msg(&f.host, &id, &text, true).await.unwrap();
                f.poll().await;
                assert_eq!(*f.pasted.borrow(), vec![text]);
                if !matched {
                    expect_missing_tail(&f, &id).await;
                } else {
                    assert_eq!(f.get_text_count(), 4);
                    assert_eq!(f.last_arg().as_deref(), Some("enter"));
                    assert!(f.host.inputs(vec![id]).await.unwrap().withdrawn.is_empty());
                }
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 17. agy.test.ts:523 ----------

    #[test]
    fn mcode_verifies_folded_paste_markers_and_accepts_unknown_counts_only_with_correct_tail() {
        run(async {
            let mut lines: Vec<String> = (0..25)
                .map(|i| {
                    if i % 5 == 4 {
                        String::new()
                    } else {
                        let base = format!("made-up line {i} ");
                        format!("{base}{}", "w".repeat(160usize.saturating_sub(base.len())))
                    }
                })
                .collect();
            lines[24] = "the last made-up line".into();
            let text = lines.join("\n");
            for (body, typed, matched) in [
                (text.as_str(), mcode_paste("[paste #1 +24 lines]the last made-up line"), Some(true)),
                (text.as_str(), mcode_paste("[paste #1 +24 lines]the last made-up lint"), None),
                (text.as_str(), mcode_paste("[paste #1 +20 lines]the last made-up line"), Some(false)),
                (&"y".repeat(70), mcode_paste("[paste #1 70 chars]"), Some(true)),
            ] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Mcode);
                let id = random_uuid();
                f.set_screen(mcode_empty());
                let vc = Rc::clone(&f.view);
                f.after_paste.replace(Some(Rc::new(move || {
                    vc.replace(typed.clone());
                })));
                deliver_msg(&f.host, &id, body, true).await.unwrap();
                f.poll().await;
                match matched {
                    None => expect_missing_tail(&f, &id).await,
                    Some(exact) => {
                        assert_eq!(f.get_text_count(), if exact { 4 } else { 5 });
                        assert_eq!(f.last_arg().as_deref(), Some("enter"));
                        assert!(f.host.inputs(vec![id]).await.unwrap().withdrawn.is_empty());
                    }
                }
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 18. commit f7429168 agy.test.ts:552 ----------

    #[test]
    fn agy_and_mcode_send_completely_folded_text_also_when_screen_above_prompt_changed() {
        run(async {
            let text = format!("{}\nthe last made-up line", "made-up words ".repeat(71).trim());
            for provider in [Provider::Mcode, Provider::Agy] {
                let word = if provider == Provider::Mcode { "paste" } else { "Pasted text" };
                for (marker, sent) in [
                    (format!("[{word} #1 {} chars]", text.len()), true),
                    (format!("[{word} #1 +1 lines]"), true),
                    (format!("[{word} #1 {} chars]", text.len() - 40), false),
                ] {
                    let f = Fixture::new(true, "unix:/fake/kitty.sock", provider);
                    let id = random_uuid();
                    if provider == Provider::Mcode {
                        f.set_screen(mcode_empty());
                    }
                    let boxed =
                        if provider == Provider::Mcode { mcode_paste(&marker) } else { agy_screen(&marker, "") };
                    let replaced = match boxed.find('\n') {
                        Some(pos) => format!("another line\nthe turn ended\n{}", &boxed[pos + 1..]),
                        None => boxed,
                    };
                    let vc = Rc::clone(&f.view);
                    f.after_paste.replace(Some(Rc::new(move || {
                        vc.replace(replaced.clone());
                    })));
                    deliver_msg(&f.host, &id, &text, true).await.unwrap();
                    f.poll().await;
                    if !sent {
                        expect_missing_tail(&f, &id).await;
                    } else {
                        assert_eq!(
                            f.call_actions(),
                            vec!["get-text", "get-text", "send-text", "get-text", "get-text", "get-text", "send-key"]
                        );
                        assert_eq!(*f.pasted.borrow(), vec![text.clone()]);
                        assert!(f.host.inputs(vec![id]).await.unwrap().withdrawn.is_empty());
                    }
                    f.host.close().await.unwrap();
                }
            }
        });
    }

    // ---------- 19. agy.test.ts:563 ----------

    #[test]
    fn mcode_sends_a_22_line_message_folded_in_middle_of_line_15_at_200_columns() {
        run(async {
            let line = |length: usize| -> String {
                "o sierra tango alpha bravo café ".repeat(14).chars().take(length).collect()
            };
            let mut lines: Vec<String> = vec![line(128); 14];
            lines.push(line(396));
            lines.push(line(201));
            lines.push(line(201));
            lines.extend(vec![line(62); 4]);
            lines.push(line(63));
            let text = lines.join("\n");
            let mut visible = vec![format!("[paste #1 +14 lines]{}", lines[14].chars().skip(64).collect::<String>())];
            visible.extend_from_slice(&lines[15..]);
            let wrapped: Vec<String> = visible
                .iter()
                .flat_map(|row| {
                    let chars: Vec<char> = row.chars().collect();
                    chars.chunks(195).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>()
                })
                .collect();
            let view = mcode_paste(&wrapped.join("\n"));
            let zone = prompt_zone(&view, Provider::Mcode).unwrap();
            assert_eq!(text.chars().count(), 2922);
            assert_eq!(zone.len(), 11);
            let zone_refs: Vec<&str> = zone.iter().map(String::as_str).collect();
            assert!(!typed_as_one(text.as_str(), &zone_refs));

            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Mcode);
            let id = random_uuid();
            f.set_screen(mcode_empty());
            let vc = Rc::clone(&f.view);
            f.after_paste.replace(Some(Rc::new(move || {
                vc.replace(view.clone());
            })));
            deliver_msg(&f.host, &id, &text, true).await.unwrap();
            f.poll().await;
            assert_eq!(
                f.call_actions(),
                vec!["get-text", "get-text", "send-text", "get-text", "get-text", "get-text", "send-key"]
            );
            assert_eq!(f.last_arg().as_deref(), Some("enter"));
            assert!(f.host.inputs(vec![id]).await.unwrap().withdrawn.is_empty());
            f.host.close().await.unwrap();
        });
    }

    // ---------- 20. agy.test.ts:586 ----------

    #[test]
    fn mcode_waits_for_two_equal_empty_layouts_before_typing() {
        run(async {
            for second in [mcode_hi(), mcode_empty().replace("case output", "new output")] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Mcode);
                f.set_screen(mcode_empty());
                let calls_c = Rc::clone(&f.calls);
                let vc = Rc::clone(&f.view);
                f.after_read.replace(Some(Rc::new(move || {
                    if calls_c.borrow().len() == 2 {
                        vc.replace(second.clone());
                    }
                    Box::pin(async {})
                })));
                deliver_msg(&f.host, &random_uuid(), "hi", true).await.unwrap();
                let start = f.now();
                f.poll().await;
                assert_eq!(f.now() - start, 300.0);
                assert!(f.pasted.borrow().is_empty());

                f.set_screen(mcode_empty());
                let vc2 = Rc::clone(&f.view);
                f.after_paste.replace(Some(Rc::new(move || {
                    vc2.replace(mcode_hi());
                })));
                f.poll().await;
                assert_eq!(*f.pasted.borrow(), vec!["hi"]);
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 21. agy.test.ts:605 ----------

    #[test]
    fn mcode_accepts_post_turn_output_above_stable_field_unless_user_prompt_submit_changes_record() {
        run(async {
            for submitted in [false, true] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Mcode);
                let id = random_uuid();
                f.set_screen(mcode_empty());
                let reads = Rc::new(Cell::new(0usize));
                let reads_c = Rc::clone(&reads);
                let vc = Rc::clone(&f.view);
                let rec_c = Rc::clone(&f.record);
                let time_c = Rc::clone(&f.time);
                f.after_paste.replace(Some(Rc::new(move || {
                    let n = reads_c.get() + 1;
                    reads_c.set(n);
                    vc.replace(mcode_hi().replace("case output", &format!("output {n}")));
                    if submitted && n == 3 {
                        let mut r = rec_c.borrow_mut();
                        r.event = Some("PreInvocation".into());
                        r.state = AgyState::Working;
                        r.state_at_ms = time_c.get();
                    }
                })));
                deliver_msg(&f.host, &id, "hi", true).await.unwrap();
                f.poll().await;
                assert_eq!(reads.get(), 3);
                assert_eq!(f.send_key_count() > 0, !submitted);
                let withdrawn = f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn;
                if submitted {
                    assert_eq!(
                        withdrawn,
                        vec![WithdrawnInput {
                            input: Input { id: id.clone(), client_id: Some(id) },
                            reason: Some("paste-unverified".into()),
                        }]
                    );
                } else {
                    assert!(withdrawn.is_empty());
                }
                let file = join(&[&f.root_str, "kitty-verify.log"]);
                if submitted {
                    assert_eq!(
                        fs::read_to_string(&file).unwrap(),
                        format!("{} mcode record-changed 2 1\n", to_iso_string(f.now()).unwrap())
                    );
                } else {
                    assert!(!Path::new(&file).exists());
                }
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 22. agy.test.ts:628 ----------

    #[test]
    fn kitty_diagnostics_keep_only_the_last_200_metadata_lines_with_owner_only_access() {
        run(async {
            for code in ["no-prompt-box", "zone-empty", "never-stable", "tail-missing"] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                let file = join(&[&f.root_str, "kitty-verify.log"]);
                fs::write(&file, format!("oldest\n{}", "older\n".repeat(199))).unwrap();
                let vc = Rc::clone(&f.view);
                let tc = Rc::clone(&f.time);
                f.after_paste.replace(Some(Rc::new(move || {
                    let s = match code {
                        "no-prompt-box" => "gone".into(),
                        "zone-empty" => agy_screen("", ""),
                        "tail-missing" => agy_screen("partial", ""),
                        _ => agy_screen(&format!("draw {}", tc.get() as i64), ""),
                    };
                    vc.replace(s);
                })));
                deliver_msg(&f.host, &random_uuid(), BODY, true).await.unwrap();
                f.poll().await;
                assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
                assert_eq!(
                    fs::read_to_string(&file).unwrap(),
                    format!(
                        "{}{} agy {code} {} 2\n",
                        "older\n".repeat(199),
                        to_iso_string(f.now()).unwrap(),
                        BODY.len()
                    )
                );
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 23. agy.test.ts:644 ----------

    #[test]
    fn agy_and_mcode_wait_for_three_equal_reads_of_unknown_fold_or_partial_text() {
        run(async {
            let text = (0..22).map(|i| format!("made-up line {i}")).collect::<Vec<_>>().join("\n");
            let leading = format!("{}made-up line 21", "\n".repeat(21));
            for provider in [Provider::Agy, Provider::Mcode] {
                for (input, final_frame, send) in [
                    (leading.as_str(), "[Pasted #1 21 lines]made-up line 21", true),
                    (text.as_str(), "[Pasted #1 20 lines]made-up line 20\nmade-up line 21", true),
                    (text.as_str(), "[Pasted #1 21 lines]made-up line 21", false),
                    (text.as_str(), "[Pasted #1 22 lines]", false),
                    (text.as_str(), "made-up line 12", false),
                ] {
                    let f = Fixture::new(true, "unix:/fake/kitty.sock", provider);
                    let id = random_uuid();
                    if provider == Provider::Mcode {
                        f.set_screen(mcode_empty());
                    }
                    let frames = Rc::new(RefCell::new(std::collections::VecDeque::from(["made", "made-up"])));
                    let vc = Rc::clone(&f.view);
                    f.after_paste.replace(Some(Rc::new(move || {
                        let next = frames.borrow_mut().pop_front().unwrap_or(final_frame);
                        let drawn = if provider == Provider::Agy { agy_screen(next, "") } else { mcode_paste(next) };
                        vc.replace(drawn);
                    })));
                    deliver_msg(&f.host, &id, input, true).await.unwrap();
                    f.poll().await;
                    if !send {
                        expect_missing_tail(&f, &id).await;
                    } else {
                        assert_eq!(
                            f.call_actions(),
                            vec![
                                "get-text",
                                "get-text",
                                "send-text",
                                "get-text",
                                "get-text",
                                "get-text",
                                "get-text",
                                "get-text",
                                "send-key"
                            ]
                        );
                        assert_eq!(f.last_arg().as_deref(), Some("enter"));
                        assert!(f.host.inputs(vec![id]).await.unwrap().withdrawn.is_empty());
                    }
                    f.host.close().await.unwrap();
                }
            }
        });
    }

    // ---------- 24. agy.test.ts:675 ----------

    #[test]
    fn a_missing_or_empty_prompt_or_dialog_after_typing_blocks_enter() {
        run(async {
            for (provider, view) in [
                (Provider::Agy, "case output".to_owned()),
                (Provider::Agy, agy_screen("", "")),
                (Provider::Agy, agy_screen("Permission required", "")),
                (Provider::Mcode, mcode_empty()),
                (Provider::Mcode, format!("{}\n{}", mcode_hi(), mcode_ask())),
                (Provider::Mcode, format!("{}\n{}", mcode_hi(), mcode_approval())),
            ] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", provider);
                let id = random_uuid();
                if provider == Provider::Mcode {
                    f.set_screen(mcode_empty());
                }
                let vc = Rc::clone(&f.view);
                f.after_paste.replace(Some(Rc::new(move || {
                    vc.replace(view.clone());
                })));
                deliver_msg(&f.host, &id, "hi", true).await.unwrap();
                f.poll().await;
                assert_eq!(*f.pasted.borrow(), vec!["hi"]);
                assert_eq!(f.send_key_count(), 0);
                assert_eq!(
                    f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn,
                    vec![WithdrawnInput {
                        input: Input { id: id.clone(), client_id: Some(id) },
                        reason: Some("paste-unverified".into()),
                    }]
                );
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 25. agy.test.ts:694 ----------

    #[test]
    fn mcode_never_types_while_ask_or_approval_panel_is_on_screen() {
        run(async {
            let empty = mcode_empty();
            let mut parts = empty.split('\n');
            let head = parts.next().unwrap();
            let prompt = parts.collect::<Vec<_>>().join("\n");
            for panel in [mcode_ask(), mcode_approval()] {
                for view in [format!("{head}\n{panel}\n{prompt}"), format!("{head}\n{panel}")] {
                    assert_eq!(prompt_zone(&view, Provider::Mcode), None);
                    let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Mcode);
                    f.update(|r| {
                        r.state = AgyState::Done;
                        r.event = Some("Stop".into());
                    });
                    let id = random_uuid();
                    f.set_screen(view);
                    deliver_msg(&f.host, &id, "hi", true).await.unwrap();
                    f.poll().await;
                    assert!(f.call_actions().iter().all(|a| a == "get-text"));
                    assert!(f.pasted.borrow().is_empty());
                    f.set_screen(mcode_empty());
                    let vc = Rc::clone(&f.view);
                    f.after_paste.replace(Some(Rc::new(move || {
                        vc.replace(mcode_hi());
                    })));
                    f.poll().await;
                    assert_eq!(*f.pasted.borrow(), vec!["hi"]);
                    f.host.close().await.unwrap();
                }
            }
            assert_eq!(
                prompt_zone(&format!("{head}\n{}\n{prompt}", mcode_ask()), Provider::Agy),
                Some(vec!["Ask Mcode to do anything".into()])
            );
        });
    }

    // ---------- 26. agy.test.ts:720 ----------

    #[test]
    fn mcode_refuses_text_over_agy_limit_with_its_own_name() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Mcode);
            let err =
                deliver_msg(&f.host, &random_uuid(), &"x".repeat(AGY_TEXT_MAX_CHARS + 1), true).await.unwrap_err();
            assert!(matches!(err, DeliveryError::Refused(_)));
            assert!(err.to_string().starts_with("mcode accepts at most "), "got: {err}");
            f.host.close().await.unwrap();
        });
    }

    // ---------- 27. agy.test.ts:728 ----------

    #[test]
    fn a_session_without_kitty_typing_uses_stop_mailbox_without_reading_screen() {
        run(async {
            for f in [
                Fixture::new(false, "unix:/fake/kitty.sock", Provider::Agy),
                Fixture::new(true, "unix:@kitty-1234", Provider::Agy),
                Fixture::new(true, "tcp:127.0.0.1:1234", Provider::Agy),
            ] {
                deliver_msg(&f.host, &random_uuid(), BODY, true).await.unwrap();
                f.poll().await;
                assert!(f.calls.borrow().is_empty());
                assert_eq!(f.run_stop().as_deref(), Some(BODY));
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 28. agy.test.ts:739 ----------

    #[test]
    fn gate_keeps_message_waiting_for_draft_dialog_working_fresh_background_then_types() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
            let id = random_uuid();
            deliver_msg(&f.host, &id, BODY, true).await.unwrap();
            f.set_screen(agy_screen("draft", ""));
            f.poll().await;
            assert_eq!(prompt_zone(&agy_screen("draft", ""), Provider::Agy), Some(vec!["draft".into()]));
            assert!(!Path::new(&format!("{}.msg", f.base)).exists());
            assert_eq!(f.call_actions(), vec!["get-text"]);

            f.set_screen(agy_screen("", "Permission required: Allow once"));
            f.poll().await;
            assert_eq!(f.call_actions(), vec!["get-text", "get-text"]);
            f.poll().await;
            assert_eq!(f.call_actions(), vec!["get-text", "get-text", "get-text"]);

            f.set_screen(agy_screen("", ""));
            f.update(|r| {
                r.event = Some("PreInvocation".into());
                r.state = AgyState::Working;
            });
            f.poll().await;
            let now = f.now();
            f.update(|r| {
                r.event = Some("Stop".into());
                r.state = AgyState::Done;
                r.state_at_ms = now;
            });
            f.poll().await;
            f.update(|r| r.background = true);
            f.advance(1_001.0);
            f.poll().await;
            assert_eq!(f.call_actions(), vec!["get-text", "get-text", "get-text"]);
            assert!(!Path::new(&format!("{}.msg", f.base)).exists());
            assert!(f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn.is_empty());

            f.update(|r| r.background = false);
            f.advance(2_000.0);
            f.poll().await;
            assert_eq!(f.send_key_count(), 1);
            assert_eq!(*f.pasted.borrow(), vec![BODY]);
            assert_eq!(f.run_stop(), None);
            let t = f.advance(150.0);
            f.update(|r| {
                r.event = Some("PreInvocation".into());
                r.state = AgyState::Working;
                r.state_at_ms = t;
            });
            f.poll().await;
            assert_eq!(
                f.host.inputs(vec![id.clone()]).await.unwrap().consumed,
                vec![Input { id: id.clone(), client_id: Some(id) }]
            );
            f.host.close().await.unwrap();
        });
    }

    // ---------- 29. agy.test.ts:781 ----------

    #[test]
    fn types_keys_on_stdin_with_four_spaces_for_tab_checks_screen_and_proves_return() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
            let id = random_uuid();
            deliver_msg(&f.host, &id, &BODY.replace("    ", "\t"), true).await.unwrap();
            f.poll().await;
            assert_eq!(prompt_zone(&agy_screen("", ""), Provider::Agy), Some(vec![String::new()]));
            assert_eq!(f.call_actions(), vec!["get-text", "get-text", "send-text", "get-text", "get-text", "send-key"]);
            for args in f.calls.borrow().iter() {
                assert_eq!(&args[0..3], &["@", "--to", "unix:/fake/kitty.sock"]);
                assert_eq!(&args[4..6], &["--match", "id:2"]);
            }
            assert_eq!(&f.calls.borrow()[2][6..], &["--bracketed-paste=disable", "--stdin"]);
            assert_eq!(*f.pasted.borrow(), vec![BODY]);
            assert_eq!(&f.calls.borrow()[5][6..], &["enter"]);
            assert!(!Path::new(&format!("{}.msg", f.base)).exists());
            let t = f.advance(150.0);
            f.update(|r| {
                r.event = Some("PreInvocation".into());
                r.state = AgyState::Working;
                r.state_at_ms = t;
            });
            f.poll().await;
            assert_eq!(
                f.host.inputs(vec![id.clone()]).await.unwrap().consumed,
                vec![Input { id: id.clone(), client_id: Some(id) }]
            );
            assert!(f.host.inputs(vec![]).await.unwrap().consumed.is_empty());
            f.host.close().await.unwrap();
        });
    }

    // ---------- 30. agy.test.ts:805 ----------

    #[test]
    fn waits_for_two_matching_full_layouts_when_typing_takes_three_reads_to_render() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
            let reads = Rc::new(Cell::new(0usize));
            let reads_c = Rc::clone(&reads);
            let vc = Rc::clone(&f.view);
            let first_line = BODY.split('\n').next().unwrap().to_owned();
            f.after_paste.replace(Some(Rc::new(move || {
                let n = reads_c.get() + 1;
                reads_c.set(n);
                if n < 3 {
                    vc.replace(agy_screen(&first_line, ""));
                }
            })));
            deliver_msg(&f.host, &random_uuid(), BODY, true).await.unwrap();
            f.poll().await;
            assert_eq!(
                f.call_actions(),
                vec!["get-text", "get-text", "send-text", "get-text", "get-text", "get-text", "get-text", "send-key"]
            );
            f.host.close().await.unwrap();
        });
    }

    // ---------- 31. agy.test.ts:816 ----------

    #[test]
    fn checks_typed_text_suffix_and_clipboard_media_above_prompt() {
        run(async {
            for (label, view, reads) in [
                ("visible suffix", agy_screen("↑ 38 more lines\nnext line\nlast line", ""), 4usize),
                ("wrong suffix", agy_screen("↑ 38 more lines\nnext line\nwrong line", ""), 0),
                ("no suffix", agy_screen("↑ 38 more lines", ""), 0),
                (
                    "clipboard media above the prompt",
                    agy_screen("next line\nlast line", "")
                        .replace("case output", "case output\n▸ 📎 1 media attached (clipboard, image/png)"),
                    5,
                ),
            ] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                let id = random_uuid();
                let text = if label == "clipboard media above the prompt" {
                    "next line\nlast line".to_owned()
                } else {
                    format!("{}next line\nlast line", "hidden line\n".repeat(38))
                };
                let vc = Rc::clone(&f.view);
                f.after_paste.replace(Some(Rc::new(move || {
                    vc.replace(view.clone());
                })));
                deliver_msg(&f.host, &id, &text, true).await.unwrap();
                f.poll().await;
                if reads == 0 {
                    expect_missing_tail(&f, &id).await;
                } else {
                    assert_eq!(f.get_text_count(), reads);
                    assert_eq!(f.last_arg().as_deref(), Some("enter"));
                    assert!(f.host.inputs(vec![id]).await.unwrap().withdrawn.is_empty());
                }
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 32. agy.test.ts:841 ----------

    #[test]
    fn after_file_list_closes_changed_fold_needs_three_equal_reads() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
            let id = random_uuid();
            let pasted_c = Rc::clone(&f.pasted);
            let vc = Rc::clone(&f.view);
            f.after_paste.replace(Some(Rc::new(move || {
                let s = if pasted_c.borrow().len() == 1 {
                    agy_screen("[fold] tial mention @bill", "enter Select")
                } else {
                    agy_screen("[new fold] tial mention @bill", "")
                };
                vc.replace(s);
            })));
            deliver_msg(&f.host, &id, "partial mention @bill", true).await.unwrap();
            f.poll().await;
            assert_eq!(*f.pasted.borrow(), vec!["partial mention @bill", " "]);
            assert_eq!(
                f.call_actions(),
                vec![
                    "get-text",
                    "get-text",
                    "send-text",
                    "get-text",
                    "get-text",
                    "get-text",
                    "send-text",
                    "get-text",
                    "get-text",
                    "get-text",
                    "send-key"
                ]
            );
            assert!(f.host.inputs(vec![id]).await.unwrap().withdrawn.is_empty());
            f.host.close().await.unwrap();
        });
    }

    // ---------- 33. agy.test.ts:855 ----------

    #[test]
    fn types_one_space_to_close_file_list_or_withdraws_paste_unverified_if_it_stays_open() {
        run(async {
            for stays_open in [false, true] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                let id = random_uuid();
                let text = "mention @bill";
                let pasted_c = Rc::clone(&f.pasted);
                let vc = Rc::clone(&f.view);
                f.after_paste.replace(Some(Rc::new(move || {
                    if stays_open || pasted_c.borrow().len() == 1 {
                        let joined = pasted_c.borrow().join("");
                        vc.replace(agy_screen(&joined, "↑/↓ Navigate · enter Select · tab Complete"));
                    }
                })));
                deliver_msg(&f.host, &id, text, true).await.unwrap();
                f.poll().await;
                assert_eq!(*f.pasted.borrow(), vec![text, " "]);
                assert_eq!(
                    &f.calls.borrow()[5][3..],
                    &["send-text", "--match", "id:2", "--bracketed-paste=disable", "--stdin"]
                );
                let mut expected =
                    vec!["get-text", "get-text", "send-text", "get-text", "get-text", "send-text", "get-text"];
                if !stays_open {
                    expected.push("send-key");
                }
                assert_eq!(f.call_actions(), expected);
                let withdrawn = f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn;
                if stays_open {
                    assert_eq!(
                        withdrawn,
                        vec![WithdrawnInput {
                            input: Input { id: id.clone(), client_id: Some(id) },
                            reason: Some("paste-unverified".into()),
                        }]
                    );
                } else {
                    assert!(withdrawn.is_empty());
                }
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 34. agy.test.ts:874 ----------

    #[test]
    fn a_kitty_idle_notice_goes_to_stop_mailbox_and_does_not_block_next_message() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
            let notice = random_uuid();
            let message = random_uuid();
            deliver_msg(&f.host, &notice, "Idle notice", false).await.unwrap();
            f.poll().await;
            assert!(Path::new(&format!("{}.msg", f.base)).exists());
            assert!(f.calls.borrow().is_empty());

            deliver_msg(&f.host, &message, BODY, true).await.unwrap();
            f.poll().await;
            assert_eq!(*f.pasted.borrow(), vec![BODY]);
            assert_eq!(f.call_actions(), vec!["get-text", "get-text", "send-text", "get-text", "get-text", "send-key"]);
            let t = f.advance(150.0);
            f.update(|r| {
                r.event = Some("PreInvocation".into());
                r.state = AgyState::Working;
                r.state_at_ms = t;
            });
            f.poll().await;
            assert_eq!(
                f.host.inputs(vec![notice, message.clone()]).await.unwrap().consumed,
                vec![Input { id: message.clone(), client_id: Some(message) }]
            );
            assert_eq!(f.run_stop().as_deref(), Some("Idle notice"));
            assert_eq!(*f.pasted.borrow(), vec![BODY]);
            f.host.close().await.unwrap();
        });
    }

    // ---------- 35. agy.test.ts:895 ----------

    #[test]
    fn kitty_delivery_expires_idle_notice_and_typed_message_with_their_own_reasons() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
            let notice = random_uuid();
            let message = random_uuid();
            f.set_screen(agy_screen("A draft", ""));
            deliver_msg(&f.host, &notice, "Idle notice", false).await.unwrap();
            deliver_msg(&f.host, &message, BODY, true).await.unwrap();
            f.poll().await;
            assert!(Path::new(&format!("{}.msg", f.base)).exists());
            assert!(f.pasted.borrow().is_empty());
            f.advance(AGY_MAILBOX_TTL_MS);
            f.poll().await;
            assert_eq!(
                f.host.inputs(vec![notice.clone(), message.clone()]).await.unwrap().withdrawn,
                vec![
                    WithdrawnInput {
                        input: Input { id: message.clone(), client_id: Some(message) },
                        reason: Some("agy-not-at-stop".into()),
                    },
                    WithdrawnInput {
                        input: Input { id: notice.clone(), client_id: Some(notice) },
                        reason: Some("expired-in-mailbox".into()),
                    },
                ]
            );
            assert_eq!(f.run_stop(), None);
            f.host.close().await.unwrap();
        });
    }

    // ---------- 36. agy.test.ts:915 ----------

    #[test]
    fn enforces_the_60_line_and_6000_character_kitty_typing_limits() {
        run(async {
            let head = BODY.split('\n').next().unwrap();
            for (lines, chars, paste) in [
                (AGY_TEXT_MAX_LINES, AGY_TEXT_MAX_CHARS, true),
                (AGY_TEXT_MAX_LINES + 1, 20_000, false),
                (AGY_TEXT_MAX_LINES, AGY_TEXT_MAX_CHARS + 1, false),
            ] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                let mut parts = vec![head.to_owned()];
                parts.extend(vec!["x".repeat(32); lines.saturating_sub(2)]);
                parts.push(String::new());
                let base = parts.join("\n");
                let text = if chars > base.len() { format!("{base}{}", "y".repeat(chars - base.len())) } else { base };
                let text_c = text.clone();
                let vc = Rc::clone(&f.view);
                f.after_paste.replace(Some(Rc::new(move || {
                    vc.replace(agy_screen(&text_c, ""));
                })));
                let id = random_uuid();
                if !paste {
                    assert!(matches!(deliver_msg(&f.host, &id, &text, true).await, Err(DeliveryError::Refused(_))));
                    f.poll().await;
                    assert!(f.calls.borrow().is_empty());
                } else {
                    deliver_msg(&f.host, &id, &text, true).await.unwrap();
                    f.poll().await;
                    assert_eq!(
                        f.call_actions(),
                        vec!["get-text", "get-text", "send-text", "get-text", "get-text", "send-key"]
                    );
                    assert_eq!(*f.pasted.borrow(), vec![text]);
                    assert_eq!(f.run_stop(), None);
                }
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 37. agy.test.ts:939 ----------

    #[test]
    fn verifies_single_and_chunked_folded_kitty_pastes_and_rejects_incomplete_folds_without_tail() {
        run(async {
            let head = BODY.split('\n').next().unwrap();
            let chunk_prefix = "[Pasted text #1 2048 chars][Pasted text #2 2048 chars]";
            let live_tail_base = "up words. Case P3 made-up words. ";
            let live_tail = format!("{live_tail_base}{} TAIL-P3 OK", "C".repeat(99 - live_tail_base.len()));
            let live_paste = format!("{head}{}{live_tail}", "X".repeat(4096 - head.len()));
            let long_tail_base = "The rest of the paste. ";
            let long_tail = format!("{long_tail_base}{}TAIL-P3 OK", "X".repeat(1894 - long_tail_base.len()));
            let line_tail = (0..20)
                .map(|i| {
                    let s = i.to_string();
                    format!("{s}{}{}", "T".repeat(99 - s.len()), if i == 19 { "Z" } else { "" })
                })
                .collect::<Vec<_>>()
                .join("\n");
            let line_paste = format!("{}\n{line_tail}", vec!["X".repeat(99); 40].join("\n"));
            let unicode_chunk = format!("{}😀", "é".repeat(1022));
            let lines_text = |n: usize| -> String {
                let mut v = vec![head.to_owned()];
                v.extend(vec!["y".repeat(64); n - 2]);
                v.push(String::new());
                v.join("\n")
            };

            let mut cases: Vec<(String, String, Option<bool>)> = vec![
                (lines_text(13), "[Pasted text #1 +12 lines]".into(), Some(true)),
                (lines_text(12), "[Pasted text #1 +11 lines]".into(), Some(true)),
                ("y".repeat(70), "[Pasted text #1 70 chars]".into(), Some(true)),
                ("y".repeat(70), "[Pasted text #1 69 chars]".into(), Some(true)),
                (
                    live_paste.clone(),
                    format!("{chunk_prefix}{}", live_tail.replace(" TAIL-P3", "\nTAIL-P3")),
                    Some(true),
                ),
                (format!("{}{long_tail}", "X".repeat(4096)), format!("{chunk_prefix}{long_tail}"), Some(true)),
                (
                    line_paste.clone(),
                    format!("[Pasted text #1 +20 lines][Pasted text #2 +20 lines]{line_tail}"),
                    Some(true),
                ),
                (
                    line_paste,
                    format!(
                        "[Pasted text #1 +20 lines][Pasted text #2 +20 lines]{}",
                        &line_tail[..line_tail.len() - 1]
                    ),
                    None,
                ),
            ];
            for count in [2048usize, 1024, 1023] {
                cases.push((
                    format!("{unicode_chunk} é😀 tail"),
                    format!("[Pasted text #1 {count} chars] é😀 tail"),
                    Some(true),
                ));
            }
            cases.push((live_paste.clone(), format!("{chunk_prefix}{}", &live_tail[..live_tail.len() - 10]), None));
            cases.push((live_paste.clone(), chunk_prefix.into(), None));
            cases.push((live_paste, format!("[Pasted text #1 2048 chars]{live_tail}"), Some(false)));

            for (text, view, matched) in cases {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                let id = random_uuid();
                let vc = Rc::clone(&f.view);
                f.after_paste.replace(Some(Rc::new(move || {
                    vc.replace(agy_screen(&view, ""));
                })));
                deliver_msg(&f.host, &id, &text, true).await.unwrap();
                f.poll().await;
                assert_eq!(*f.pasted.borrow(), vec![text]);
                match matched {
                    None => expect_missing_tail(&f, &id).await,
                    Some(exact) => {
                        assert_eq!(f.get_text_count(), if exact { 4 } else { 5 });
                        assert_eq!(f.last_arg().as_deref(), Some("enter"));
                        let t = f.advance(150.0);
                        f.update(|r| {
                            r.event = Some("PreInvocation".into());
                            r.state = AgyState::Working;
                            r.state_at_ms = t;
                        });
                        f.poll().await;
                        assert_eq!(
                            f.host.inputs(vec![id.clone()]).await.unwrap().consumed,
                            vec![Input { id: id.clone(), client_id: Some(id) }]
                        );
                    }
                }
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 38. agy.test.ts:983 ----------

    #[test]
    fn unverified_text_waits_at_most_30_seconds_and_stays_unsent() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
            let id = random_uuid();
            let vc = Rc::clone(&f.view);
            let tc = Rc::clone(&f.time);
            f.after_paste.replace(Some(Rc::new(move || {
                vc.replace(agy_screen(&format!("drawing {}", tc.get() as i64), ""));
            })));
            deliver_msg(&f.host, &id, BODY, true).await.unwrap();
            let start = f.now();
            f.poll().await;
            assert_eq!(f.now() - start, 30_300.0);
            let mut expected = vec!["get-text", "get-text", "send-text"];
            expected.extend(vec!["get-text"; 200]);
            assert_eq!(f.call_actions(), expected);
            assert_eq!(
                f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn,
                vec![WithdrawnInput {
                    input: Input { id: id.clone(), client_id: Some(id) },
                    reason: Some("paste-unverified".into()),
                }]
            );
            assert!(f.host.inputs(vec![]).await.unwrap().withdrawn.is_empty());
            f.advance(2_000.0);
            f.poll().await;
            assert_eq!(f.call_actions(), expected);
            assert!(!Path::new(&format!("{}.msg", f.base)).exists());
            f.host.close().await.unwrap();
        });
    }

    // ---------- 39. agy.test.ts:1003 ----------

    #[test]
    fn verifies_wrapped_kitty_typing_and_rejects_partial_drafts_without_tail() {
        run(async {
            let wrapped_start = "[ASB Bridge peer message from Fixture, sessionId";
            let wrapped_id = "11111111-2222-4333-8444-555555555555";
            let wrapped_frame = format!("{wrapped_start} {wrapped_id}. Reply with asb-bridge send_message.]");
            let cases: Vec<(Vec<String>, bool, &str)> = vec![
                (
                    vec![
                        wrapped_start.into(),
                        format!("{wrapped_id}. Reply with asb-bridge"),
                        "send_message.]".into(),
                        "Next line".into(),
                    ],
                    true,
                    "Next line",
                ),
                (
                    vec![
                        format!("{wrapped_start} {}", &wrapped_id[..17]),
                        format!("{}. Reply with asb-bridge", &wrapped_id[17..]),
                        "send_message.]".into(),
                        "Next line".into(),
                    ],
                    true,
                    "Next line",
                ),
                (
                    vec![
                        wrapped_start.into(),
                        format!("{wrapped_id}. Reply with asb-bridge"),
                        "send_message.]".into(),
                        "> quoted".into(),
                    ],
                    true,
                    "> quoted",
                ),
                (
                    vec![
                        wrapped_start.into(),
                        format!("{wrapped_id}. Reply with asb-bridge"),
                        "send_message.]".into(),
                        "Next line│".into(),
                    ],
                    true,
                    "Next line│",
                ),
                (
                    vec![
                        wrapped_start.into(),
                        format!("{wrapped_id}. Reply with asb-bridge"),
                        "list_sessions.]".into(),
                        "Next line".into(),
                    ],
                    false,
                    "Next line",
                ),
                (
                    vec![wrapped_start.into(), format!("{wrapped_id}. Reply with asb-bridge"), "send_message.]".into()],
                    false,
                    "Next line",
                ),
                (vec![wrapped_start.into(), format!("{wrapped_id}. Reply with asb-bridge")], false, "Next line"),
                (vec![String::new()], false, "Next line"),
            ];
            for (lines, verified, message_body) in cases {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                let border = "─".repeat(71);
                let zone = lines
                    .iter()
                    .enumerate()
                    .map(|(i, line)| {
                        let inner = if i == 0 { format!("> {line}") } else { format!("  {line}") };
                        let pad = 71usize.saturating_sub(inner.chars().count());
                        format!("│{inner}{}│", " ".repeat(pad))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let empty = lines[0].is_empty();
                let screen_text = format!("case output\n╭{border}╮\n{zone}\n╰{border}╯\n");
                let vc = Rc::clone(&f.view);
                f.after_paste.replace(Some(Rc::new(move || {
                    vc.replace(screen_text.clone());
                })));
                let id = random_uuid();
                deliver_msg(&f.host, &id, &format!("{wrapped_frame}\n{message_body}"), true).await.unwrap();
                f.poll().await;
                assert_eq!(f.get_text_count(), if verified { 4 } else { 202 });
                if verified {
                    assert_eq!(&f.calls.borrow().last().unwrap()[6..], &["enter"]);
                    let t = f.advance(150.0);
                    f.update(|r| {
                        r.event = Some("PreInvocation".into());
                        r.state = AgyState::Working;
                        r.state_at_ms = t;
                    });
                    f.poll().await;
                    assert_eq!(
                        f.host.inputs(vec![id.clone()]).await.unwrap().consumed,
                        vec![Input { id: id.clone(), client_id: Some(id) }]
                    );
                } else if !empty {
                    expect_missing_tail(&f, &id).await;
                } else {
                    assert_eq!(
                        f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn,
                        vec![WithdrawnInput {
                            input: Input { id: id.clone(), client_id: Some(id) },
                            reason: Some("paste-unverified".into()),
                        }]
                    );
                }
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 40. agy.test.ts:1041 ----------

    #[test]
    fn never_retries_or_clears_kitty_typing_when_text_event_target_or_return_proof_fails() {
        run(async {
            for changed in ["text", "event", "target", "no proof"] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
                let vc = Rc::clone(&f.view);
                let rec_c = Rc::clone(&f.record);
                let tc = Rc::clone(&f.time);
                let vf = Rc::clone(&f.valid_focus);
                f.after_paste.replace(Some(Rc::new(move || {
                    if changed == "text" {
                        vc.replace(agy_screen("", ""));
                    }
                    if changed == "event" {
                        let t = tc.get() + 10.0;
                        tc.set(t);
                        let mut r = rec_c.borrow_mut();
                        r.event = Some("PreInvocation".into());
                        r.state_at_ms = t;
                    }
                    if changed == "target" {
                        vf.set(false);
                    }
                })));
                let id = random_uuid();
                deliver_msg(&f.host, &id, BODY, true).await.unwrap();
                f.poll().await;
                assert_eq!(f.send_key_count() > 0, changed == "no proof");
                if changed == "text" {
                    let non_get: Vec<String> = f.call_actions().into_iter().filter(|a| a != "get-text").collect();
                    assert_eq!(non_get, vec!["send-text"]);
                }
                f.advance(PROOF_MS + 1.0);
                f.poll().await;
                if changed == "no proof" {
                    assert_eq!(
                        f.host.inputs(vec![id.clone()]).await.unwrap().lost,
                        vec![Input { id: id.clone(), client_id: Some(id) }]
                    );
                    assert!(f.host.inputs(vec![]).await.unwrap().lost.is_empty());
                } else {
                    assert_eq!(
                        f.host.inputs(vec![id.clone()]).await.unwrap().withdrawn,
                        vec![WithdrawnInput {
                            input: Input { id: id.clone(), client_id: Some(id) },
                            reason: Some("paste-unverified".into()),
                        }]
                    );
                }
                assert!(!Path::new(&format!("{}.msg", f.base)).exists());
                f.host.close().await.unwrap();
            }
        });
    }

    // ---------- 41. agy.test.ts:1068 ----------

    #[test]
    fn a_taken_file_without_pre_invocation_becomes_lost_taking_wins_over_60_minute_expiry() {
        run(async {
            let f = Fixture::new(false, "", Provider::Agy);
            let id = random_uuid();
            let next = random_uuid();
            deliver_msg(&f.host, &id, BODY, true).await.unwrap();
            deliver_msg(&f.host, &next, BODY, true).await.unwrap();
            f.poll().await;
            assert_eq!(f.run_stop().as_deref(), Some(BODY));
            assert!(f.calls.borrow().is_empty());
            f.advance(AGY_MAILBOX_TTL_MS + 1.0);
            f.poll().await;
            let res = f.host.inputs(vec![id.clone(), next.clone()]).await.unwrap();
            assert_eq!(res.consumed, vec![]);
            assert_eq!(res.lost, vec![Input { id: id.clone(), client_id: Some(id) }]);
            assert_eq!(
                res.withdrawn,
                vec![WithdrawnInput {
                    input: Input { id: next.clone(), client_id: Some(next) },
                    reason: Some("expired-in-mailbox".into()),
                }]
            );
            assert!(f.host.inputs(vec![]).await.unwrap().lost.is_empty());
            f.host.close().await.unwrap();
        });
    }

    // ---------- 42. agy.test.ts:1085 ----------

    #[test]
    fn a_file_missing_without_taken_marker_becomes_lost_only_after_ten_seconds() {
        run(async {
            let f = Fixture::new(false, "", Provider::Agy);
            let id = random_uuid();
            deliver_msg(&f.host, &id, BODY, false).await.unwrap();
            f.poll().await;
            fs::remove_file(format!("{}.msg", f.base)).unwrap();
            f.poll().await;
            f.advance(CLAIM_MS - 1.0);
            f.poll().await;
            assert!(f.host.inputs(vec![id.clone()]).await.unwrap().lost.is_empty());
            f.advance(1.0);
            f.poll().await;
            assert_eq!(
                f.host.inputs(vec![id.clone()]).await.unwrap().lost,
                vec![Input { id: id.clone(), client_id: Some(id) }]
            );
            f.host.close().await.unwrap();
        });
    }

    // ---------- 43. agy.test.ts:1102 ----------

    #[test]
    fn sends_delivered_receipt_only_for_proven_input_released_from_hold_and_drop_receipt_for_withdrawal() {
        run(async {
            let f = Fixture::new(false, "", Provider::Agy);
            let sender = FixtureSender::start(&f).await;
            let record = Rc::new(RefCell::new(f.update(|_| {})));
            let mut cfg = AgyBindConfig::new(Some(identity()), f.env.clone(), f.root_str.clone(), Platform::Linux);
            cfg.kitty_delivery = false;
            let rec_r = Rc::clone(&record);
            cfg.read = Rc::new(move || {
                let r = rec_r.borrow().clone();
                Box::pin(async move { Ok(vec![r]) })
            });
            cfg.start_of = Rc::new(|_| Box::pin(async { Some("333".into()) }));
            let tn = Rc::clone(&f.time);
            cfg.now = Rc::new(move || tn.get());
            let binding = AgyBinding::new(cfg);

            binding.tick().await.unwrap();
            let bridge = binding.current(Some(&meta(&f.id))).unwrap().bridge;
            let proven = sender.transmit(&bridge, "first", "accepted").await;
            let unclear = sender.transmit(&bridge, "second", "accepted").await;
            let refused = sender.transmit(&bridge, "third", "accepted").await;
            assert_eq!(unread_count(&bridge), 3);
            binding.tick().await.unwrap();
            assert!(f.run_stop().unwrap().contains("first"));
            let taken_ms = fs::metadata(format!("{}.taken", f.base))
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs_f64()
                * 1000.0;
            record.replace(f.update(|r| {
                r.event = Some("PreInvocation".into());
                r.state = AgyState::Working;
                r.state_at_ms = taken_ms.ceil() + 1.0;
            }));
            binding.tick().await.unwrap();
            binding.tick().await.unwrap();
            record.replace(f.update(|r| {
                r.event = Some("Stop".into());
                r.state = AgyState::Done;
            }));
            assert_eq!(f.run_stop(), None);
            assert!(f.run_stop().unwrap().contains("second"));
            f.advance(6_000.0);
            binding.tick().await.unwrap();
            binding.tick().await.unwrap();
            f.advance(AGY_MAILBOX_TTL_MS);
            binding.tick().await.unwrap();
            binding.tick().await.unwrap();
            assert_eq!(unread_count(&bridge), 0);
            assert_eq!(
                [
                    msg_status(&bridge, &proven).as_deref(),
                    msg_status(&bridge, &unclear).as_deref(),
                    msg_status(&bridge, &refused).as_deref()
                ],
                [Some("accepted"), Some("unknown"), Some("dropped")]
            );
            let recs = sender.receipts();
            assert_eq!(recs.len(), 1);
            assert_eq!(recs[0]["action"], "peer_message_status");
            assert_eq!(recs[0]["orig_msg_id"], refused);
            assert_eq!(recs[0]["status"], "dropped");
            assert_eq!(recs[0]["drop_reason"], "expired-in-mailbox");

            bridge.set_policy(Policy::Hold).await.unwrap();
            let held = sender.transmit(&bridge, "fourth", "held").await;
            bridge.set_policy(Policy::Accept).await.unwrap();
            assert_eq!(msg_status(&bridge, &held).as_deref(), Some("accepted"));
            let pairs = |v: Vec<Value>| -> Vec<(String, String)> {
                v.into_iter()
                    .map(|r| (r["orig_msg_id"].as_str().unwrap().into(), r["status"].as_str().unwrap().into()))
                    .collect()
            };
            assert_eq!(
                pairs(sender.wait_receipts(2).await),
                vec![(refused.clone(), "dropped".into()), (held.clone(), "held".into())]
            );
            binding.tick().await.unwrap();
            assert!(f.run_stop().unwrap().contains("fourth"));
            let taken2 = fs::metadata(format!("{}.taken", f.base))
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs_f64()
                * 1000.0;
            record.replace(f.update(|r| {
                r.event = Some("PreInvocation".into());
                r.state = AgyState::Working;
                r.state_at_ms = taken2.ceil() + 1.0;
            }));
            binding.tick().await.unwrap();
            binding.tick().await.unwrap();
            assert_eq!(unread_count(&bridge), 0);
            assert_eq!(
                pairs(sender.wait_receipts(3).await),
                vec![(refused, "dropped".into()), (held.clone(), "held".into()), (held, "delivered".into()),]
            );
            binding.close().await.unwrap();
            sender.close();
        });
    }

    // ---------- 45. agy.test.ts:1201 ----------

    #[test]
    fn agy_and_mcode_restore_waiting_messages_during_two_hour_turn_in_order_and_receipt_only_proven() {
        run(async {
            for provider in [Provider::Agy, Provider::Mcode] {
                let f = Fixture::new(true, "unix:/fake/kitty.sock", provider);
                let sender = FixtureSender::start(&f).await;
                let state = join(&[&f.root_str, "state"]);
                let config = f.env.get("CLAUDE_CONFIG_DIR").unwrap().clone();
                let mut host = f.host.clone();
                let mut bridge =
                    Bridge::with_env(&f.id, &config, &state, "", Rc::new(host.clone()), f.env.clone()).unwrap();

                bridge.start(&f.root_str, &f.root_str, None).await.unwrap();
                bridge.set_policy(Policy::Hold).await.unwrap();
                let expired = sender.transmit(&bridge, "expired", "held").await;
                let second = sender.transmit(&bridge, "second", "held").await;
                let first = sender.transmit(&bridge, "first", "held").await;
                bridge.set_policy(Policy::Accept).await.unwrap();

                let working = f.update(|r| {
                    r.event = Some("PreInvocation".into());
                    r.state = AgyState::Working;
                });
                f.advance(50.0 * 60_000.0);
                host.poll(Some(working.clone())).await.unwrap();
                if let Some(fut) = bridge.update_runtime(&agy_runtime(Some(&working)), false).unwrap() {
                    fut.await;
                }
                {
                    let db = Connection::open(join(&[&state, &format!("{}.sqlite", f.id)])).unwrap();
                    db.execute("UPDATE messages SET expires_at=1 WHERE id=?1", [&expired]).unwrap();
                    db.execute("UPDATE messages SET created_at=created_at-60 WHERE id=?1", [&first]).unwrap();
                }
                f.advance(20.0 * 60_000.0);
                // Crash-like restart (close Bridge without graceful host.close).
                bridge.close().await.unwrap();
                host = f.make_host();
                bridge = Bridge::with_env(&f.id, &config, &state, "", Rc::new(host.clone()), f.env.clone()).unwrap();
                bridge.start(&f.root_str, &f.root_str, None).await.unwrap();

                assert_eq!(unread_count(&bridge), 2);
                host.poll(Some(working.clone())).await.unwrap();
                if let Some(fut) = bridge.update_runtime(&agy_runtime(Some(&working)), false).unwrap() {
                    fut.await;
                }
                f.advance(50.0 * 60_000.0);
                assert_eq!(msg_status(&bridge, &expired).as_deref(), Some("dropped"));
                let delivered = || -> Vec<String> {
                    sender
                        .receipts()
                        .into_iter()
                        .filter(|r| r["status"] == "delivered")
                        .map(|r| r["orig_msg_id"].as_str().unwrap().into())
                        .collect()
                };
                assert!(delivered().is_empty());

                let run_idle = |f: &Fixture, h: &TerminalHost, b: &Bridge| {
                    let at = f.now() - 2_000.0;
                    f.set_screen(if provider == Provider::Agy { agy_screen("", "") } else { mcode_empty() });
                    if provider == Provider::Mcode {
                        let pasted_c = Rc::clone(&f.pasted);
                        let vc = Rc::clone(&f.view);
                        f.after_paste.replace(Some(Rc::new(move || {
                            let last = pasted_c.borrow().last().cloned().unwrap_or_default().replace('\n', " ");
                            vc.replace(mcode_paste(&last));
                        })));
                    }
                    let rec = f.update(|r| {
                        r.event = Some("Stop".into());
                        r.state = AgyState::Idle;
                        r.state_at_ms = at;
                    });
                    let h = h.clone();
                    let b = b.clone();
                    async move {
                        h.poll(Some(rec.clone())).await.unwrap();
                        if let Some(fut) = b.update_runtime(&agy_runtime(Some(&rec)), false).unwrap() {
                            fut.await;
                        }
                    }
                };

                run_idle(&f, &host, &bridge).await;
                assert!(f.pasted.borrow()[0].contains("first"));
                assert!(delivered().is_empty());
                let t = f.advance(100.0);
                let pre = f.update(|r| {
                    r.event = Some("PreInvocation".into());
                    r.state = AgyState::Working;
                    r.state_at_ms = t;
                });
                host.poll(Some(pre.clone())).await.unwrap();
                if let Some(fut) = bridge.update_runtime(&agy_runtime(Some(&pre)), false).unwrap() {
                    fut.await;
                }
                let _ = sender.wait_receipts(5).await;
                assert_eq!(delivered(), vec![first.clone()]);

                f.pasted.borrow_mut().clear();
                f.advance(3_000.0);
                run_idle(&f, &host, &bridge).await;
                assert!(f.pasted.borrow()[0].contains("second"));

                bridge.close().await.unwrap();
                host = f.make_host();
                bridge = Bridge::with_env(&f.id, &config, &state, "", Rc::new(host.clone()), f.env.clone()).unwrap();
                bridge.start(&f.root_str, &f.root_str, None).await.unwrap();
                run_idle(&f, &host, &bridge).await;
                assert_eq!(msg_status(&bridge, &second).as_deref(), Some("unknown"));
                assert_eq!(unread_count(&bridge), 0);
                assert_eq!(f.send_key_count(), 2);
                assert_eq!(delivered(), vec![first]);

                host.close().await.unwrap();
                bridge.close().await.unwrap();
                sender.close();
            }
        });
    }

    // ---------- 46. agy.test.ts:1263 ----------

    #[test]
    fn enter_without_turn_proof_logs_only_text_shape() {
        run(async {
            let f = Fixture::new(true, "unix:/fake/kitty.sock", Provider::Agy);
            deliver_msg(&f.host, &random_uuid(), BODY, true).await.unwrap();
            f.poll().await;
            f.advance(PROOF_MS);
            f.poll().await;
            assert_eq!(
                fs::read_to_string(join(&[&f.root_str, "kitty-verify.log"])).unwrap(),
                format!("{} agy enter-no-turn {} 2\n", to_iso_string(f.now()).unwrap(), BODY.len())
            );
            f.host.close().await.unwrap();
        });
    }

    // ---------- 47. agy.test.ts:1274 (all 3 scenarios) ----------

    /// Plays a test with real time limits one more time when it fails: on a busy computer a limit can end first. The output has the texts of both.
    fn twice(play: impl Fn()) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&play)).is_err() {
            println!("The first play failed. The second one:");
            play();
        }
    }

    #[test]
    fn mcode_keeper_close_waits_for_turn_proof() {
        twice(|| {
            run(async {
                for scenario in ["Enter", "taken mailbox", "no proof"] {
                    let mailbox = scenario == "taken mailbox";
                    let proven = scenario != "no proof";
                    let f = Fixture::new(!mailbox, "unix:/fake/kitty.sock", Provider::Mcode);
                    let sender = FixtureSender::start(&f).await;
                    let state = join(&[&f.root_str, "state"]);
                    let config = f.env.get("CLAUDE_CONFIG_DIR").unwrap().clone();
                    let mut host = f.host.clone();
                    let mut bridge =
                        Bridge::with_env(&f.id, &config, &state, "", Rc::new(host.clone()), f.env.clone()).unwrap();

                    bridge.start(&f.root_str, &f.root_str, None).await.unwrap();
                    bridge.set_policy(Policy::Hold).await.unwrap();
                    let id = sender.transmit(&bridge, "keeper input", "held").await;
                    bridge.set_policy(Policy::Accept).await.unwrap();
                    f.set_screen(mcode_empty());
                    let pasted_c = Rc::clone(&f.pasted);
                    let vc = Rc::clone(&f.view);
                    f.after_paste.replace(Some(Rc::new(move || {
                        let last = pasted_c.borrow().last().cloned().unwrap_or_default().replace('\n', " ");
                        vc.replace(mcode_paste(&last));
                    })));
                    f.poll().await;
                    if mailbox {
                        assert!(f.run_stop().unwrap().contains("keeper input"));
                    }
                    let start = f.now();
                    let fired = Rc::new(Cell::new(false));
                    let fired_c = Rc::clone(&fired);
                    let tc = Rc::clone(&f.time);
                    let rc = Rc::clone(&f.record);
                    f.on_proof_wait.replace(Some(Rc::new(move || {
                        if proven && !fired_c.get() && tc.get() >= start + 300.0 {
                            fired_c.set(true);
                            let mut r = rc.borrow_mut();
                            r.event = Some("PreInvocation".into());
                            r.state = AgyState::Working;
                            r.state_at_ms = tc.get();
                        }
                    })));
                    host.close().await.unwrap();
                    if let Some(fut) = bridge.update_runtime(&agy_runtime(None), false).unwrap() {
                        fut.await;
                    }
                    let waited = f.now() - start;
                    if proven {
                        assert!((300.0..2000.0).contains(&waited), "waited={waited}");
                    } else {
                        assert_eq!(waited, 2_000.0);
                    }
                    assert_eq!(msg_status(&bridge, &id).as_deref(), Some(if proven { "accepted" } else { "unknown" }));
                    assert_eq!(unread_count(&bridge), 0);
                    bridge.close().await.unwrap();

                    host = f.make_host();
                    bridge =
                        Bridge::with_env(&f.id, &config, &state, "", Rc::new(host.clone()), f.env.clone()).unwrap();
                    bridge.start(&f.root_str, &f.root_str, None).await.unwrap();
                    f.set_screen(mcode_empty());
                    let at = f.now() - 2_000.0;
                    let stop_rec = f.update(|r| {
                        r.event = Some("Stop".into());
                        r.state = AgyState::Idle;
                        r.state_at_ms = at;
                    });
                    host.poll(Some(stop_rec)).await.unwrap();
                    let enters =
                        f.calls.borrow().iter().filter(|a| a.last().map(String::as_str) == Some("enter")).count();
                    assert_eq!(enters, if mailbox { 0 } else { 1 });
                    assert!(!Path::new(&format!("{}.msg", f.base)).exists());
                    let statuses: Vec<String> = sender
                        .receipts()
                        .into_iter()
                        .filter(|r| r["orig_msg_id"] == id)
                        .map(|r| r["status"].as_str().unwrap().into())
                        .collect();
                    assert_eq!(statuses, if proven { vec!["held", "delivered"] } else { vec!["held"] });

                    host.close().await.unwrap();
                    bridge.close().await.unwrap();
                    sender.close();
                }
            });
        });
    }

    // ---------- 48 & 49. agy-reregister.test.ts (both tests) ----------

    #[test]
    fn three_contested_polls_keep_agy_receiver_and_deliver_each_in_flight_message_once() {
        run(async {
            let home = temp_dir("asb-agy-bind-");
            let home_str = home.path().to_str().unwrap().to_owned();
            let config = join(&[&home_str, "claude"]);
            let env = env_from(&[("HOME", &home_str), ("XDG_RUNTIME_DIR", &home_str), ("CLAUDE_CONFIG_DIR", &config)]);
            let id = random_uuid();
            let now = js::now_ms() as f64;
            let base_rec = AgyRecord {
                conversation_id: id.clone(),
                workspace: home_str.clone(),
                state: AgyState::Idle,
                state_at_ms: now,
                created_at_ms: now,
                process: Some(ProcessIdentity { pid: std::process::id(), start_ticks: "333".into() }),
                kitty_window_id: None,
                kitty_pid: None,
                kitty_listen_on: None,
                background: false,
                transcript_mtime_path: None,
                event: Some("SessionStart".into()),
                parent_conversation_id: None,
                agent_name: None,
            };
            let rows = Rc::new(RefCell::new(vec![base_rec.clone()]));
            let pending_rx: Rc<RefCell<Option<oneshot::Receiver<Vec<AgyRecord>>>>> = Rc::new(RefCell::new(None));

            let mut cfg = AgyBindConfig::new(
                Some(ProcessIdentity { pid: std::process::id(), start_ticks: "333".into() }),
                env.clone(),
                home_str.clone(),
                Platform::Linux,
            );
            cfg.kitty_delivery = false;
            let rows_r = Rc::clone(&rows);
            let pend_r = Rc::clone(&pending_rx);
            cfg.read = Rc::new(move || {
                let rx = pend_r.borrow_mut().take();
                let current = rows_r.borrow().clone();
                Box::pin(async move {
                    match rx {
                        Some(rx) => Ok(rx.await.unwrap_or(current)),
                        None => Ok(current),
                    }
                })
            });
            cfg.start_of = Rc::new(|_| Box::pin(async { Some("333".into()) }));
            let binding = AgyBinding::new(cfg);

            let sender_inbox = inbox(&home_str, |_| Ok(()), Some("sender.sock"), None).unwrap();
            let ppid = rustix::process::getppid().map_or(1, |p| p.as_raw_nonzero().get() as u32);
            let sender_row = register(
                &config,
                &random_uuid(),
                &sender_inbox.address,
                &home_str,
                "idle",
                None,
                RegisterIdentity {
                    pid: ppid,
                    proc_start: None,
                    entrypoint: Some("cli".into()),
                    name_base: Some(Rc::new(|_, _| "fixture".into())),
                    extra: Default::default(),
                },
            )
            .await
            .unwrap();

            binding.tick().await.unwrap();
            let bound = binding.current(Some(&meta(&id))).unwrap();
            let peer = find_peer(&config, &id).unwrap();
            assert_eq!(peer.agy_conversation_id.as_deref(), Some(id.as_str()));
            assert!(peer.name.to_string_lossy().ends_with(&id[id.len() - 2..]));
            let sock = peer.messaging_socket_path.clone();
            let inode = fs::metadata(&sock).unwrap().ino();
            let claim = bound.bridge.session().unwrap();
            let db =
                Connection::open(join(&[&home_str, ".local", "state", "asb-bridge", "agy", &format!("{id}.sqlite")]))
                    .unwrap();

            for i in 0..3usize {
                let mut root = base_rec.clone();
                root.state_at_ms = js::now_ms() as f64;
                root.event = Some("Stop".into());
                let mut rival = root.clone();
                rival.conversation_id = random_uuid();
                rival.state_at_ms = root.state_at_ms + 1.0;
                rival.event = Some(if i == 0 { "SessionStart" } else { "Stop" }.into());
                let next_rows = if i == 1 {
                    let mut older = base_rec.clone();
                    older.conversation_id = random_uuid();
                    older.state_at_ms = base_rec.state_at_ms - 1.0;
                    vec![rival, older]
                } else {
                    vec![root.clone(), rival]
                };
                rows.replace(next_rows.clone());

                let (tx, rx) = oneshot::channel();
                pending_rx.replace(Some(rx));
                let b_poll = binding.clone();
                let poll_task = spawn_local(async move { b_poll.tick().await.unwrap() });
                tokio::task::yield_now().await;

                // Verify claim, socket, and registry row stay intact while poll is in flight.
                let has_claim: i64 =
                    db.query_row("SELECT count(*) FROM receiver WHERE singleton=1", [], |r| r.get(0)).unwrap();
                assert_eq!(has_claim, 1);
                assert!(Path::new(&sock).exists());
                assert!(peers(&config).unwrap().iter().any(|p| p.session_id == id));

                let msg_id = random_uuid();
                let text = format!("Fixture message {i}");
                let frame = Lossless::from(json!({
                    "msgV": 1,
                    "type": "user",
                    "msg_id": msg_id,
                    "from": sender_inbox.address,
                    "session_id": id,
                    "message": { "role": "user", "content": text }
                }));
                assert!(send_frames(&config, &peer, &[frame.clone(), frame], SendOptions::default()).await.unwrap());
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while std::time::Instant::now() < deadline
                    && msg_status(&bound.bridge, &msg_id).as_deref() != Some("accepted")
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                assert_eq!(msg_status(&bound.bridge, &msg_id).as_deref(), Some("accepted"));

                let _ = tx.send(next_rows);
                poll_task.await.unwrap();

                assert_eq!(binding.current(Some(&meta(&id))).unwrap().instance_id, bound.instance_id);
                assert_eq!(bound.bridge.session().unwrap(), claim);
                assert_eq!(fs::metadata(&sock).unwrap().ino(), inode);
                let peer_after = find_peer(&config, &id).unwrap();
                assert_eq!(peer_after.session_id, peer.session_id);
                assert_eq!(peer_after.name, peer.name);
                assert_eq!(peer_after.messaging_socket_path, sock);

                if i == 1 {
                    assert_eq!(
                        take_agy_mailbox(&StopHook { conversation_id: &id, continuation_active: false }, &env).unwrap(),
                        None
                    );
                    rows.replace(vec![root.clone()]);
                    binding.tick().await.unwrap();
                }
                let taken = take_agy_mailbox(&StopHook { conversation_id: &id, continuation_active: false }, &env)
                    .unwrap()
                    .unwrap()
                    .to_string_lossy();
                assert!(taken.ends_with(&text), "taken={taken}");
                let mut pre = root;
                pre.event = Some("PreInvocation".into());
                pre.state = AgyState::Working;
                pre.state_at_ms = (js::now_ms() + 1) as f64;
                rows.replace(vec![pre]);
                binding.tick().await.unwrap();
                assert_eq!(unread_count(&bound.bridge), 0);
                assert_eq!(
                    take_agy_mailbox(&StopHook { conversation_id: &id, continuation_active: false }, &env).unwrap(),
                    None
                );
                binding.tick().await.unwrap();
                assert_eq!(
                    take_agy_mailbox(&StopHook { conversation_id: &id, continuation_active: false }, &env).unwrap(),
                    None
                );
            }

            binding.close().await.unwrap();
            let _ = sender_row.close();
            sender_inbox.close().await.unwrap();
        });
    }

    #[test]
    fn a_new_agy_pid_gets_a_fresh_receiver_claim_without_changing_conversation_identity() {
        run(async {
            let home = temp_dir("asb-agy-rebind-");
            let home_str = home.path().to_str().unwrap().to_owned();
            let config = join(&[&home_str, "claude"]);
            let env = env_from(&[("HOME", &home_str), ("XDG_RUNTIME_DIR", &home_str), ("CLAUDE_CONFIG_DIR", &config)]);
            let id = random_uuid();
            let now = js::now_ms() as f64;
            let rec = AgyRecord {
                conversation_id: id.clone(),
                workspace: home_str.clone(),
                state: AgyState::Idle,
                state_at_ms: now,
                created_at_ms: now,
                process: Some(ProcessIdentity { pid: std::process::id(), start_ticks: "333".into() }),
                kitty_window_id: None,
                kitty_pid: None,
                kitty_listen_on: None,
                background: false,
                transcript_mtime_path: None,
                event: Some("SessionStart".into()),
                parent_conversation_id: None,
                agent_name: None,
            };
            let mut next_proc =
                Command::new("/bin/sleep").arg("30").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
            let rows = Rc::new(RefCell::new(vec![rec.clone()]));
            let make_bind = |pid: u32| {
                let mut cfg = AgyBindConfig::new(
                    Some(ProcessIdentity { pid, start_ticks: "333".into() }),
                    env.clone(),
                    home_str.clone(),
                    Platform::Linux,
                );
                cfg.pid = pid;
                cfg.kitty_delivery = false;
                let rr = Rc::clone(&rows);
                cfg.read = Rc::new(move || {
                    let v = rr.borrow().clone();
                    Box::pin(async move { Ok(v) })
                });
                cfg.start_of = Rc::new(|_| Box::pin(async { Some("333".into()) }));
                AgyBinding::new(cfg)
            };
            let first = make_bind(std::process::id());
            let second = make_bind(next_proc.id());

            first.tick().await.unwrap();
            let original = find_peer(&config, &id).unwrap();
            let claim = first.current(Some(&meta(&id))).unwrap().bridge.session().unwrap();
            first.close().await.unwrap();
            assert!(peers(&config).unwrap().is_empty());

            let mut moved = rec;
            moved.process = Some(ProcessIdentity { pid: next_proc.id(), start_ticks: "333".into() });
            rows.replace(vec![moved.clone()]);
            second.tick().await.unwrap();
            let replacement = find_peer(&config, &id).unwrap();
            assert_eq!(replacement.pid, next_proc.id());
            assert_eq!(replacement.session_id, original.session_id);
            assert_eq!(replacement.name, original.name);
            assert_ne!(replacement.messaging_socket_path, original.messaging_socket_path);
            let restarted = second.current(Some(&meta(&id))).unwrap();
            assert_ne!(restarted.bridge.session().unwrap().unwrap().generation, claim.unwrap().generation);

            let mut rival = moved;
            rival.conversation_id = random_uuid();
            rival.event = Some("PreInvocation".into());
            rival.state_at_ms = (js::now_ms() + 1) as f64;
            rows.borrow_mut().push(rival);
            second.tick().await.unwrap();
            assert_eq!(second.current(Some(&meta(&id))).unwrap().instance_id, restarted.instance_id);
            assert_eq!(peers(&config).unwrap().len(), 1);
            assert_eq!(peers(&config).unwrap()[0].pid, replacement.pid);

            first.close().await.unwrap();
            second.close().await.unwrap();
            let _ = next_proc.kill();
            let _ = next_proc.wait();
        });
    }
}
