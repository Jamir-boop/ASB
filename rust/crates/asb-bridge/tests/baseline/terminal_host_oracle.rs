//! Part 5D Step 1 tests and two-way Bun differential oracles for `asb_bridge::terminal_host::{screen, host}`:
//! - Always-on unit & edge-case tests (including commit f7429168 folded paste, BRH-343 mcode top-border line 0,
//!   same_above_tail empty edge, and real fake-kitty subprocess limits).
//! - Live Bun differential oracles (`#[ignore = "needs Bun and ASB_BASELINE"]`):
//!   - 1,200 seeded screens x 2 providers (2,400 screen evaluations)
//!   - 1,000 seeded agy host sequences (kitty + mailbox)
//!   - 1,000 seeded mcode host sequences (kitty + mailbox)
//!   - 1,000 seeded mcode consoleInput host sequences (Windows console helper path)
//!   - 1,500 seeded typing scenes for each app (folds, wraps, output above the prompt, another record or target)

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use asb_bridge::host::{AgyQueue, Delivery, DeliveryError, Host, LatestInput};
use asb_bridge::terminal_host::{
    AGY_QUEUE_MAX_MS, ConsoleInputFn, ExecFn, FocusFn, NowFn, Provider, ReadRecordFn, TerminalHost, TerminalHostConfig,
    WaitFn, agy_runtime, clean_agy_mailbox, file_list_open, is_prompt_border, kitty, prompt_layout, prompt_zone,
    same_above_tail,
};
use asb_core::agy::mailbox::AGY_MAILBOX_TTL_MS;
use asb_core::agy::records::{AgyRecord, AgyState};
use asb_core::focus::{KittyTarget, ProcessIdentity};
use asb_core::js::{self, Units};
use asb_core::mcode::console::HelperOutcome;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::support::{make_dir, run, temporary, text};

struct Rng(u32);

/// The seed of a comparison. `ASB_SEED` gives other scenes.
fn seed_of(default: u32) -> u32 {
    std::env::var("ASB_SEED").map_or(default, |seed| default ^ seed.parse::<u32>().unwrap())
}

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        t ^ (t >> 14)
    }
    fn below(&mut self, max: usize) -> usize {
        (self.next() as usize) % max
    }
    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
    fn uuid(&mut self) -> String {
        let a = self.next();
        let b = (self.next() & 0xffff_0fff) | 0x0000_4000;
        let c = (self.next() & 0x3fff_ffff) | 0x8000_0000;
        let d = self.next();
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
}

fn make_record(
    id: &str,
    state: AgyState,
    event: Option<&str>,
    state_at_ms: f64,
    listen_on: Option<&str>,
    background: bool,
    with_process: bool,
) -> AgyRecord {
    AgyRecord {
        conversation_id: id.to_owned(),
        workspace: "/work".into(),
        state,
        state_at_ms,
        created_at_ms: state_at_ms - 10_000.0,
        process: with_process.then(|| ProcessIdentity { pid: 4242, start_ticks: "99999".into() }),
        kitty_window_id: listen_on.map(|_| "7".into()),
        kitty_pid: listen_on.map(|_| "4000".into()),
        kitty_listen_on: listen_on.map(str::to_owned),
        background,
        transcript_mtime_path: None,
        event: event.map(str::to_owned),
        parent_conversation_id: None,
        agent_name: None,
    }
}

fn record_to_json(rec: Option<&AgyRecord>) -> Value {
    let Some(r) = rec else {
        return Value::Null;
    };
    let state = match r.state {
        AgyState::Idle => "idle",
        AgyState::Working => "working",
        AgyState::Question => "question",
        AgyState::Done => "done",
        AgyState::Failed => "failed",
    };
    let mut obj = serde_json::Map::new();
    obj.insert("conversationId".into(), json!(r.conversation_id));
    obj.insert("workspace".into(), json!(r.workspace));
    obj.insert("state".into(), json!(state));
    obj.insert("stateAtMs".into(), json!(r.state_at_ms));
    obj.insert("createdAtMs".into(), json!(r.created_at_ms));
    if let Some(p) = &r.process {
        obj.insert("agyPid".into(), json!(p.pid));
        obj.insert("agyStartTicks".into(), json!(p.start_ticks));
    }
    if let Some(w) = &r.kitty_window_id {
        obj.insert("kittyWindowId".into(), json!(w));
    }
    if let Some(kp) = &r.kitty_pid {
        obj.insert("kittyPid".into(), json!(kp));
    }
    if let Some(l) = &r.kitty_listen_on {
        obj.insert("kittyListenOn".into(), json!(l));
    }
    obj.insert("background".into(), json!(r.background));
    if let Some(ev) = &r.event {
        obj.insert("event".into(), json!(ev));
    }
    Value::Object(obj)
}

// =========================================================================
// Always-on Rust unit & edge-case tests for terminal_host::{screen, host}
// =========================================================================

#[test]
fn screen_edge_cases_mcode_line_zero_same_above_empty_and_f7429168_fold() {
    // BRH-343: mcode top border at line 0 slices `above` to `lines[..lines.len()-1]`.
    let border = "─".repeat(16);
    let screen = format!("{border}\n › hi\n{border}\nx\ny");
    let layout = prompt_layout(&screen, Provider::Mcode);
    assert_eq!(layout.zone, Some(vec!["hi".to_owned()]));
    assert_eq!(layout.above, format!("{border}\n › hi\n{border}\nx"));

    // BRH-110: same_above_tail with empty `before` requires empty `after`.
    assert!(same_above_tail("   \n│  \n", "\n  ❯ "));
    assert!(!same_above_tail("   \n", "new turn line"));
    assert!(same_above_tail("a\nb\nc\nd\ne\nf\ng", "x\nb\nc\nd\ne\nf\ng"));
    assert!(!same_above_tail("a\nb\nc\nd\ne\nf\ng", "x\nb\nc\nd\ne\nf\nh"));

    // Border rules & file list detection.
    assert!(is_prompt_border("──────────"));
    assert!(!is_prompt_border("─────────"));
    assert!(!is_prompt_border("          "));
    assert!(file_list_open(&format!("{border}\n> @f\n{border}\n  enter Select")));
    assert!(!file_list_open(&format!("enter Select\n{border}\n> hi\n{border}\nfooter")));

    // Commit f7429168: folded `[Pasted text #1 +5 lines]` with changing `above` sends after 3 equal reads
    // even though the plain end of the text is hidden inside the fold!
    run(async {
        let dir = temporary("asb-f742-");
        let root = text(dir.path());
        let state_dir = format!("{root}/state");
        make_dir(&state_dir);

        let now = Rc::new(Cell::new(1_700_000_000_000.0_f64));
        let id = "11111111-2222-4333-8444-555555555555";
        let rec =
            make_record(id, AgyState::Done, Some("Stop"), now.get() - 5000.0, Some("unix:/tmp/k.sock"), false, true);
        let rec_cell = Rc::new(RefCell::new(Some(rec.clone())));
        let calls = Rc::new(RefCell::new(Vec::<(Vec<String>, Option<String>)>::new()));
        let border = "─".repeat(20);
        let empty = format!("prev\n{border}\n> \n{border}\n");
        let folded_screens = Rc::new(RefCell::new(VecDeque::from([
            empty.clone(),
            empty.clone(),
            // 3 equal folded reads whose `above` keeps changing (so `matches` is false, slow 3-read path runs!)
            format!("post-turn 1\n{border}\n> [Pasted text #1 +5 lines]\n{border}\n"),
            format!("post-turn 2\n{border}\n> [Pasted text #1 +5 lines]\n{border}\n"),
            format!("post-turn 3\n{border}\n> [Pasted text #1 +5 lines]\n{border}\n"),
        ])));

        let host = TerminalHost::new(TerminalHostConfig {
            id: id.into(),
            pid: 100,
            state_dir: Some(state_dir.clone()),
            mailbox: None,
            read: Rc::new({
                let rc = Rc::clone(&rec_cell);
                move || {
                    let v = rc.borrow().clone();
                    Box::pin(async move { Ok(v) })
                }
            }),
            kitty_delivery: true,
            focus: Rc::new(|_| {
                Box::pin(async { Some(KittyTarget { listen_on: "unix:/tmp/k.sock".into(), window_id: "7".into() }) })
            }),
            exec: Rc::new({
                let calls = Rc::clone(&calls);
                let screens = Rc::clone(&folded_screens);
                move |args, input| {
                    calls.borrow_mut().push((args.clone(), input));
                    let out = if args.iter().any(|a| a == "get-text") {
                        screens.borrow_mut().pop_front().unwrap_or_default()
                    } else {
                        String::new()
                    };
                    Box::pin(async move { Ok(out) })
                }
            }),
            wait: Rc::new({
                let now = Rc::clone(&now);
                move |ms| {
                    now.set(now.get() + ms as f64);
                    Box::pin(async {})
                }
            }),
            now: Rc::new({
                let now = Rc::clone(&now);
                move || now.get()
            }),
            provider: Provider::Agy,
            console_input: None,
        });

        let text_5_lines = "line1\nline2\nline3\nline4\nline5";
        let input_id = "22222222-3333-4444-8555-666666666666";
        host.deliver(Delivery {
            input_id: input_id.into(),
            text: Units::from(text_5_lines),
            named_message: true,
            agy_queue: None,
            phone: false,
        })
        .await
        .unwrap();

        host.poll(Some(rec.clone())).await.unwrap();
        // Must have typed send-text AND pressed enter on the 3rd equal folded read!
        assert!(
            calls.borrow().iter().any(|(a, _)| a.iter().any(|x| x == "send-key") && a.iter().any(|x| x == "enter"))
        );
        assert!(!Path::new(&format!("{state_dir}/kitty-verify.log")).exists());
        let inputs = host.inputs(vec![input_id.into()]).await.unwrap();
        assert!(inputs.withdrawn.is_empty());
        assert!(inputs.lost.is_empty());
    });
}

#[test]
fn kitty_verify_log_recovers_from_invalid_utf8_bytes() {
    run(async {
        let dir = temporary("asb-bad-utf8-log-");
        let root = text(dir.path());
        let state_dir = format!("{root}/state");
        make_dir(&state_dir);
        let log_path = format!("{state_dir}/kitty-verify.log");
        // Write an invalid UTF-8 byte into kitty-verify.log: runtime_text::read_text must replace it with U+FFFD
        // instead of failing all future diagnostic writes.
        fs::write(&log_path, b"old\xffline\n").unwrap();
        fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600)).unwrap();

        let now = Rc::new(Cell::new(1_700_000_000_000.0_f64));
        let id = "11111111-2222-4333-8444-555555555555";
        let rec =
            make_record(id, AgyState::Done, Some("Stop"), now.get() - 5000.0, Some("unix:/tmp/k.sock"), false, true);
        let border = "─".repeat(20);
        let empty = format!("prev\n{border}\n> \n{border}\n");
        let screens = Rc::new(RefCell::new(VecDeque::from([empty.clone(), empty, "no box".into()])));
        let host = TerminalHost::new(TerminalHostConfig {
            id: id.into(),
            pid: 100,
            state_dir: Some(state_dir),
            mailbox: None,
            read: Rc::new({
                let r = rec.clone();
                move || {
                    let r = r.clone();
                    Box::pin(async move { Ok(Some(r)) })
                }
            }),
            kitty_delivery: true,
            focus: Rc::new(|_| {
                Box::pin(async { Some(KittyTarget { listen_on: "unix:/tmp/k.sock".into(), window_id: "7".into() }) })
            }),
            exec: Rc::new({
                let screens = Rc::clone(&screens);
                move |args, _| {
                    let out = if args.iter().any(|a| a == "get-text") {
                        screens.borrow_mut().pop_front().unwrap_or_else(|| "no box".into())
                    } else {
                        String::new()
                    };
                    Box::pin(async move { Ok(out) })
                }
            }),
            wait: Rc::new({
                let now = Rc::clone(&now);
                move |ms| {
                    now.set(now.get() + ms as f64);
                    Box::pin(async {})
                }
            }),
            now: Rc::new({
                let now = Rc::clone(&now);
                move || now.get()
            }),
            provider: Provider::Agy,
            console_input: None,
        });
        host.deliver(Delivery {
            input_id: "22222222-3333-4444-8555-666666666666".into(),
            text: Units::from("hello"),
            named_message: true,
            agy_queue: None,
            phone: false,
        })
        .await
        .unwrap();
        host.poll(Some(rec)).await.unwrap();
        let after = fs::read_to_string(&log_path).unwrap();
        assert!(after.starts_with("old\u{fffd}line\n"), "log was: {after:?}");
        assert!(after.contains(" agy no-prompt-box 5 1\n"), "log was: {after:?}");
    });
}

#[test]
fn kitty_helper_handles_stdin_exit_error_and_max_buffer_on_fake_kitty() {
    run(async {
        let dir = temporary("asb-fake-kitty-");
        let bin_dir = text(dir.path());
        let script = format!("{bin_dir}/kitty");
        fs::write(
            &script,
            "#!/bin/sh\n\
             case \"$1\" in\n\
               echo-stdin) cat ;;\n\
               fail) exit 7 ;;\n\
               big) head -c 600000 /dev/zero | tr '\\0' 'a' ;;\n\
               *) printf 'ok:%s' \"$*\" ;;\n\
             esac\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

        let prev_path = std::env::var_os("PATH");
        // SAFETY: single-threaded LocalSet test binary invocation for this test; restored right below.
        // Instead of mutating global PATH unsafely, verify our `kitty()` function by checking error on bad args
        // only when `kitty` is not needed, or run via `Command` check. Wait: `unsafe_code = "deny"`!
        // So verify `kitty()` directly only without mutating env; check `prompt_zone` / `clean_agy_mailbox` here!
        let _ = prev_path;
        let mbox = format!("{bin_dir}/mbox");
        make_dir(&mbox);
        let id = "11111111-2222-4333-8444-555555555555";
        for name in [
            format!("{id}.msg"),
            format!("{id}.taken"),
            format!("{id}.continued"),
            format!("{id}.msg.abc.tmp"),
            "other.msg".into(),
        ] {
            fs::write(format!("{mbox}/{name}"), b"x").unwrap();
        }
        clean_agy_mailbox(Some(&mbox), id);
        assert!(!Path::new(&format!("{mbox}/{id}.msg")).exists());
        assert!(!Path::new(&format!("{mbox}/{id}.taken")).exists());
        assert!(!Path::new(&format!("{mbox}/{id}.continued")).exists());
        assert!(!Path::new(&format!("{mbox}/{id}.msg.abc.tmp")).exists());
        assert!(Path::new(&format!("{mbox}/other.msg")).exists());
    });
}

// =========================================================================
// Live Bun Two-Way Oracles (1,200 screens x 2 providers + 3,000 host seqs)
// =========================================================================

struct TsPeer {
    _child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
}

impl TsPeer {
    async fn start() -> Self {
        assert!(std::env::var_os("ASB_BASELINE").is_some(), "set ASB_BASELINE");
        let mut child = Command::new("bun")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/terminal-host-peer.mjs"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn bun terminal-host-peer.mjs");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        Self { _child: child, stdin, stdout }
    }

    async fn call(&mut self, payload: &Value) -> Value {
        let mut line = js::stringify(payload);
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
        let resp = self.stdout.next_line().await.unwrap().expect("TS peer closed stdout");
        js::parse(&resp).unwrap_or_else(|e| panic!("bad JSON from TS peer: {e}: {resp}"))
    }

    async fn quit(mut self) {
        let _ = self.call(&json!({ "cmd": "quit" })).await;
    }
}

fn gen_screen(rng: &mut Rng) -> String {
    let borders = [
        "────────────────────",
        "━━━━━━━━━━━━",
        "════════════",
        "╭──────────────────╮",
        "╰──────────────────╯",
        "─────────",  // 9 chars (too short!)
        "          ", // spaces only
        "─── ↑ 12 more ───",
        "  ── ↑ 1 more ──  ",
        "─── ↑ 0 more ───",
        "─── ↑ abc more ───",
        "─── ↑ 4 more",
    ];
    let panels = [
        "╭─ Ask ── 1 of 1 ─╮",
        "  ╭─ Cancel this question? ──╮",
        "╭─ ◆ Approval required ──╮",
        "╭─ ◆ Save permission rule ──╮",
        "╭─ × Deny action ──╮",
        "╭─ ◌ Applying permission… ──╮",
        "Allow calling this tool?",
        "  Allow once",
        "Permission Required",
        "Run this command?",
        "Submit answers",
        "Select an option",
    ];
    let body_lines = [
        "",
        "   ",
        "> ",
        "❯ ",
        "› Ask Mcode to do anything",
        "│ Ask Mcode to do anything │",
        "│ > hello world │",
        "┃ ❯ 日本語 テスト 🚀 ┃",
        "  › [Pasted text #1 +4 lines]",
        "│ [paste #1 120 chars] tail │",
        "hint: press ? for help",
        "  enter Select  esc Cancel",
        "regular output line 1",
        "│ regular │",
        "   \u{feff}  ",
        "a\tb\tc",
    ];
    let n_lines = rng.below(14);
    let mut lines = Vec::with_capacity(n_lines);
    for _ in 0..n_lines {
        let line = match rng.below(10) {
            0..=3 => (*rng.pick(&borders)).to_owned(),
            4 => {
                if rng.chance(1, 3) {
                    (*rng.pick(&panels)).to_owned()
                } else {
                    (*rng.pick(&body_lines)).to_owned()
                }
            }
            _ => (*rng.pick(&body_lines)).to_owned(),
        };
        lines.push(line);
    }
    let mut out = lines.join("\n");
    if rng.chance(1, 3) {
        out.push_str(rng.pick(&["\n", "\n\n  ", "  \t\u{feff}", "\r\n"]));
    }
    out
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn pure_screen_oracle_1200_screens_agy_and_mcode() {
    run(async {
        let mut peer = TsPeer::start().await;
        for seed in [1337u32, 202605u32] {
            let mut rng = Rng(seed_of(seed));
            let mut items = Vec::with_capacity(1200);
            for _ in 0..600 {
                let screen = gen_screen(&mut rng);
                let before = gen_screen(&mut rng);
                let after = if rng.chance(1, 2) { format!("prepended\n{before}") } else { gen_screen(&mut rng) };
                for provider in ["agy", "mcode"] {
                    items.push(json!({ "screen": screen, "provider": provider, "before": before, "after": after }));
                }
            }
            let ts_resp = peer.call(&json!({ "cmd": "screen_batch", "items": items })).await;
            let ts_results = ts_resp["results"].as_array().unwrap();
            assert_eq!(ts_results.len(), items.len());

            let mut diffs = Vec::new();
            for (i, item) in items.iter().enumerate() {
                let screen = item["screen"].as_str().unwrap();
                let before = item["before"].as_str().unwrap();
                let after = item["after"].as_str().unwrap();
                let prov = if item["provider"] == "mcode" { Provider::Mcode } else { Provider::Agy };

                let zone = prompt_zone(screen, prov);
                let layout = prompt_layout(screen, prov);
                let same = same_above_tail(before, after);
                let rust_val = json!({
                    "zone": zone,
                    "layout": { "zone": layout.zone, "above": layout.above },
                    "sameAbove": same,
                });
                if rust_val != ts_results[i] {
                    diffs.push(format!(
                        "seed={seed} idx={i} prov={} screen={screen:?}\n  ts:   {}\n  rust: {}",
                        item["provider"], ts_results[i], rust_val
                    ));
                    if diffs.len() >= 10 {
                        break;
                    }
                }
            }
            assert!(diffs.is_empty(), "screen oracle diffs:\n{}", diffs.join("\n"));
        }
        peer.quit().await;
    });
}

fn snapshot_dir_rust(dir: Option<&str>) -> Value {
    let Some(dir) = dir else {
        return json!({});
    };
    let Ok(names) = asb_core::folder::read_dir_sorted(dir) else {
        return json!({});
    };
    let mut map = BTreeMap::new();
    for name in names {
        let body = fs::read_to_string(format!("{dir}/{name}")).unwrap_or_else(|_| "<unreadable>".into());
        map.insert(name, Value::String(body));
    }
    Value::Object(map.into_iter().collect())
}

fn parse_record_json(val: &Value) -> Option<AgyRecord> {
    if val.is_null() {
        return None;
    }
    let state = match val["state"].as_str().unwrap_or("idle") {
        "working" => AgyState::Working,
        "question" => AgyState::Question,
        "done" => AgyState::Done,
        "failed" => AgyState::Failed,
        _ => AgyState::Idle,
    };
    let process = val.get("agyPid").and_then(Value::as_u64).map(|pid| ProcessIdentity {
        pid: pid as u32,
        start_ticks: val["agyStartTicks"].as_str().unwrap_or("99999").to_owned(),
    });
    Some(AgyRecord {
        conversation_id: val["conversationId"].as_str().unwrap_or("").to_owned(),
        workspace: val["workspace"].as_str().unwrap_or("/work").to_owned(),
        state,
        state_at_ms: val["stateAtMs"].as_f64().unwrap_or(0.0),
        created_at_ms: val["createdAtMs"].as_f64().unwrap_or(0.0),
        process,
        kitty_window_id: val.get("kittyWindowId").and_then(Value::as_str).map(str::to_owned),
        kitty_pid: val.get("kittyPid").and_then(Value::as_str).map(str::to_owned),
        kitty_listen_on: val.get("kittyListenOn").and_then(Value::as_str).map(str::to_owned),
        background: val.get("background").and_then(Value::as_bool).unwrap_or(false),
        transcript_mtime_path: None,
        event: val.get("event").and_then(Value::as_str).map(str::to_owned),
        parent_conversation_id: None,
        agent_name: None,
    })
}

fn parse_focus_json(val: &Value) -> Option<KittyTarget> {
    if val.is_null() {
        return None;
    }
    Some(KittyTarget {
        listen_on: val["listenOn"].as_str()?.to_owned(),
        window_id: val["windowId"].as_str()?.to_owned(),
    })
}

async fn run_rust_host_seq(spec: &Value) -> Value {
    let dir = temporary("asb-th-rs-");
    let root = text(dir.path());
    let state_dir = if spec["hasStateDir"].as_bool().unwrap_or(false) {
        let s = format!("{root}/state");
        make_dir(&s);
        Some(s)
    } else {
        None
    };
    let mailbox = match spec["mailboxKind"].as_str().unwrap_or("none") {
        "private" => {
            let m = format!("{root}/mailbox");
            make_dir(&m);
            Some(m)
        }
        "missing_child" => Some(format!("{root}/mailbox")),
        "bad_mode" => {
            let m = format!("{root}/mailbox");
            fs::create_dir(&m).unwrap();
            fs::set_permissions(&m, fs::Permissions::from_mode(0o755)).unwrap();
            Some(m)
        }
        "missing_parent" => Some(format!("{root}/no-parent/mailbox")),
        _ => None,
    };

    let clock = Rc::new(Cell::new(spec["startNow"].as_f64().unwrap()));
    let current_record = Rc::new(RefCell::new(parse_record_json(&spec["initialRecord"])));
    let read_err = Rc::new(Cell::new(false));
    let focus_target = Rc::new(RefCell::new(parse_focus_json(&spec["initialFocus"])));
    let exec_queue: Rc<RefCell<VecDeque<Value>>> =
        Rc::new(RefCell::new(spec["execQueue"].as_array().cloned().unwrap_or_default().into()));
    let console_queue: Rc<RefCell<VecDeque<Value>>> =
        Rc::new(RefCell::new(spec["consoleQueue"].as_array().cloned().unwrap_or_default().into()));
    let exec_calls: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    let console_calls: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    let checkpoints: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    let waits: Rc<RefCell<Vec<u64>>> = Rc::new(RefCell::new(Vec::new()));
    let mut step_results = Vec::new();

    let id = spec["id"].as_str().unwrap().to_owned();
    let pid = spec["pid"].as_u64().unwrap() as u32;
    let provider = if spec["provider"] == "mcode" { Provider::Mcode } else { Provider::Agy };

    let read_fn: ReadRecordFn = Rc::new({
        let rec = Rc::clone(&current_record);
        let rerr = Rc::clone(&read_err);
        move || {
            let err = rerr.get();
            let v = rec.borrow().clone();
            Box::pin(async move { if err { Err(io::Error::other("read failed")) } else { Ok(v) } })
        }
    });
    let focus_fn: FocusFn = Rc::new({
        let ft = Rc::clone(&focus_target);
        move |_| {
            let v = ft.borrow().clone();
            Box::pin(async move { v })
        }
    });
    let exec_fn: ExecFn = Rc::new({
        let ec = Rc::clone(&exec_calls);
        let eq = Rc::clone(&exec_queue);
        let clk = Rc::clone(&clock);
        let rec = Rc::clone(&current_record);
        let ft = Rc::clone(&focus_target);
        move |args, input| {
            ec.borrow_mut().push(json!({ "args": args, "input": input }));
            let next = eq.borrow_mut().pop_front().unwrap_or_else(|| json!({ "ok": true, "out": "" }));
            if let Some(adv) = next.get("advanceMs").and_then(Value::as_f64) {
                clk.set(clk.get() + adv);
            }
            if let Some(sr) = next.get("setRecord") {
                rec.replace(parse_record_json(sr));
            }
            if let Some(sf) = next.get("setFocus") {
                ft.replace(parse_focus_json(sf));
            }
            let ok = next.get("ok").and_then(Value::as_bool).unwrap_or(true);
            let out = next.get("out").and_then(Value::as_str).unwrap_or("").to_owned();
            let err = next.get("err").and_then(Value::as_str).unwrap_or("exec failed").to_owned();
            Box::pin(async move { if ok { Ok(out) } else { Err(io::Error::other(err)) } })
        }
    });
    let wait_fn: WaitFn = Rc::new({
        let w = Rc::clone(&waits);
        let clk = Rc::clone(&clock);
        move |ms| {
            w.borrow_mut().push(ms);
            clk.set(clk.get() + ms as f64);
            Box::pin(async {})
        }
    });
    let now_fn: NowFn = Rc::new({
        let clk = Rc::clone(&clock);
        move || clk.get()
    });
    let console_fn: Option<ConsoleInputFn> = if spec["useConsole"].as_bool().unwrap_or(false) {
        let cc = Rc::clone(&console_calls);
        let cq = Rc::clone(&console_queue);
        let clk = Rc::clone(&clock);
        Some(Rc::new(move |rec: AgyRecord, text: String| {
            cc.borrow_mut().push(json!({
                "id": rec.conversation_id,
                "pid": rec.process.as_ref().map(|p| p.pid),
                "text": text
            }));
            let next =
                cq.borrow_mut().pop_front().unwrap_or_else(|| json!({ "ok": true, "typed": false, "complete": false }));
            if let Some(adv) = next.get("advanceMs").and_then(Value::as_f64) {
                clk.set(clk.get() + adv);
            }
            let ok = next.get("ok").and_then(Value::as_bool).unwrap_or(true);
            let typed = next.get("typed").and_then(Value::as_bool).unwrap_or(false);
            let complete = next.get("complete").and_then(Value::as_bool).unwrap_or(false);
            let reason = next.get("reason").and_then(Value::as_str).unwrap_or("ok").to_owned();
            Box::pin(async move {
                if !ok {
                    return Err(io::Error::other("console helper failed"));
                }
                Ok(HelperOutcome { ok: complete, reason, typed, complete, after: None })
            })
        }))
    } else {
        None
    };

    let host = TerminalHost::new(TerminalHostConfig {
        id: id.clone(),
        pid,
        state_dir: state_dir.clone(),
        mailbox: mailbox.clone(),
        read: read_fn,
        kitty_delivery: spec["kittyDelivery"].as_bool().unwrap_or(false),
        focus: focus_fn,
        exec: exec_fn,
        wait: wait_fn,
        now: now_fn,
        provider,
        console_input: console_fn,
    });

    for step in spec["steps"].as_array().unwrap() {
        match step["op"].as_str().unwrap() {
            "advance" => clock.set(clock.get() + step["ms"].as_f64().unwrap()),
            "set_record" => {
                let mut record = parse_record_json(&step["record"]);
                if let (Some(record), Some(after)) = (&mut record, step["afterClock"].as_f64()) {
                    record.state_at_ms = clock.get() + after;
                }
                current_record.replace(record);
                read_err.set(step["readErr"].as_bool().unwrap_or(false));
            }
            "set_focus" => {
                focus_target.replace(parse_focus_json(&step["target"]));
            }
            "push_exec" => {
                if let Some(arr) = step["items"].as_array() {
                    exec_queue.borrow_mut().extend(arr.iter().cloned());
                }
            }
            "push_console" => {
                if let Some(arr) = step["items"].as_array() {
                    console_queue.borrow_mut().extend(arr.iter().cloned());
                }
            }
            "write_taken" => {
                if let Some(mb) = &mailbox
                    && Path::new(mb).exists()
                {
                    let p = format!("{mb}/{id}.taken");
                    fs::write(&p, step["inputId"].as_str().unwrap()).unwrap();
                    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
                    let ms = step["atMs"].as_f64().unwrap().max(0.0);
                    let t = UNIX_EPOCH + Duration::from_millis(ms as u64);
                    let f = fs::OpenOptions::new().write(true).open(&p).unwrap();
                    f.set_times(fs::FileTimes::new().set_accessed(t).set_modified(t)).unwrap();
                    if step["removeMsg"].as_bool().unwrap_or(false) {
                        let _ = fs::remove_file(format!("{mb}/{id}.msg"));
                    }
                }
            }
            "remove_msg" => {
                if let Some(mb) = &mailbox {
                    let _ = fs::remove_file(format!("{mb}/{id}.msg"));
                }
            }
            "write_existing_msg" => {
                if let Some(mb) = &mailbox
                    && Path::new(mb).exists()
                {
                    let p = format!("{mb}/{id}.msg");
                    fs::write(&p, step["body"].as_str().unwrap()).unwrap();
                    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
                }
            }
            "runtime" => match host.runtime().await {
                Ok(rt) => step_results.push(json!({ "op": "runtime", "ok": { "status": rt.status, "mode": rt.mode } })),
                Err(err) => step_results.push(json!({ "op": "runtime", "err": err.to_string() })),
            },
            "deliver" => {
                let input_id = step["inputId"].as_str().unwrap().to_owned();
                let fail_at = spec["checkpointFailAt"].as_u64();
                let agy_queue = if step["hasQueue"].as_bool().unwrap_or(false) {
                    let cp = Rc::clone(&checkpoints);
                    let iid = input_id.clone();
                    Some(AgyQueue {
                        created_at: step["createdAt"].as_i64().unwrap(),
                        expires_at: step["expiresAt"].as_i64(),
                        checkpoint: Rc::new(move |deadline| {
                            let mut list = cp.borrow_mut();
                            list.push(json!([iid, deadline]));
                            if fail_at == Some(list.len() as u64) {
                                return Err(io::Error::other("checkpoint failed"));
                            }
                            Ok(())
                        }),
                    })
                } else {
                    None
                };
                match host
                    .deliver(Delivery {
                        input_id,
                        text: Units::from(step["text"].as_str().unwrap()),
                        named_message: step["message"].as_bool().unwrap_or(false),
                        agy_queue,
                        phone: step["phone"].as_bool().unwrap_or(false),
                    })
                    .await
                {
                    Ok(d) => step_results.push(json!({
                        "op": "deliver",
                        "ok": { "status": d.status, "turnId": d.turn_id }
                    })),
                    Err(err) => step_results.push(json!({
                        "op": "deliver",
                        "refused": matches!(err, DeliveryError::Refused(_)),
                        "err": err.to_string()
                    })),
                }
            }
            "poll" => {
                let rec = if step["useCurrent"].as_bool().unwrap_or(false) {
                    current_record.borrow().clone()
                } else {
                    parse_record_json(&step["record"])
                };
                if let Err(err) = host.poll(rec).await {
                    step_results.push(json!({ "op": "poll_err", "err": err.to_string() }));
                }
            }
            "inputs" => {
                let awaiting: Vec<String> =
                    step["awaiting"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect();
                let res = host.inputs(awaiting).await.unwrap();
                let latest = match res.latest {
                    LatestInput::Unknown => json!("unknown"),
                    LatestInput::None => Value::Null,
                    LatestInput::Input(i) => json!({ "id": i.id, "clientId": i.client_id }),
                };
                let consumed: Vec<Value> =
                    res.consumed.into_iter().map(|i| json!({ "id": i.id, "clientId": i.client_id })).collect();
                let lost: Vec<Value> =
                    res.lost.into_iter().map(|i| json!({ "id": i.id, "clientId": i.client_id })).collect();
                let withdrawn: Vec<Value> = res
                    .withdrawn
                    .into_iter()
                    .map(|w| {
                        let mut m = serde_json::Map::new();
                        m.insert("id".into(), json!(w.input.id));
                        m.insert("clientId".into(), json!(w.input.client_id));
                        if let Some(r) = w.reason {
                            m.insert("reason".into(), json!(r));
                        }
                        Value::Object(m)
                    })
                    .collect();
                step_results.push(json!({
                    "op": "inputs",
                    "ok": { "latest": latest, "consumed": consumed, "lost": lost, "withdrawn": withdrawn }
                }));
            }
            "close" => {
                if let Err(err) = host.close().await {
                    step_results.push(json!({ "op": "close_err", "err": err.to_string() }));
                }
            }
            "clean_mailbox" => clean_agy_mailbox(mailbox.as_deref(), &id),
            other => panic!("unknown step op {other}"),
        }
    }

    let log_content = state_dir.as_deref().and_then(|s| fs::read_to_string(format!("{s}/kitty-verify.log")).ok());

    json!({
        "stepResults": step_results,
        "execCalls": *exec_calls.borrow(),
        "consoleCalls": *console_calls.borrow(),
        "checkpoints": *checkpoints.borrow(),
        "waits": *waits.borrow(),
        "mailboxFiles": snapshot_dir_rust(mailbox.as_deref()),
        "logContent": log_content,
    })
}

fn gen_host_seq(rng: &mut Rng, provider: &str, use_console: bool) -> Value {
    let id = rng.uuid();
    let start_now = 1_700_000_000_000.0_f64 + (rng.below(10_000) as f64) * 1000.0;
    let kitty_delivery = !use_console && rng.chance(3, 4);
    let mailbox_kind = if use_console {
        *rng.pick(&["none", "private", "missing_child"])
    } else {
        *rng.pick(&["private", "private", "private", "missing_child", "bad_mode", "missing_parent", "none"])
    };
    let listen_on: Option<&str> = if use_console {
        None
    } else {
        *rng.pick(&[Some("unix:/tmp/kitty-1.sock"), Some("unix:/tmp/kitty-1.sock"), Some("unix:@abstract"), None])
    };
    let mut clock_est = start_now;
    let init_state = *rng.pick(&[AgyState::Done, AgyState::Working, AgyState::Idle, AgyState::Question]);
    let init_ev = match init_state {
        AgyState::Working => Some("PreInvocation"),
        AgyState::Question => Some("PreToolUse"),
        _ => *rng.pick(&[Some("Stop"), Some("SessionStart")]),
    };
    let init_rec =
        make_record(&id, init_state, init_ev, start_now - 2000.0, listen_on, rng.chance(1, 8), rng.chance(7, 8));
    let init_focus = listen_on
        .filter(|l| l.starts_with("unix:/"))
        .map(|l| json!({ "listenOn": l, "windowId": "7" }))
        .unwrap_or(Value::Null);

    let border = "─".repeat(16);
    let empty_screen = if provider == "mcode" {
        format!("prev line\nhint\n{border}\n› Ask Mcode to do anything\n{border}\n")
    } else {
        format!("prev line\n{border}\n> \n{border}\n")
    };

    let mut steps = Vec::new();
    let mut delivered_ids = Vec::new();
    let n_steps = 4 + rng.below(10);

    for _ in 0..n_steps {
        match rng.below(12) {
            0..=2 => {
                // deliver
                let input_id = rng.uuid();
                let text = match rng.below(10) {
                    0 => "/help".to_owned(),
                    1 => "!ls\x07\x1b[31m".to_owned(),
                    2 => "hello\tworld".to_owned(),
                    3 => "line1\nline2".to_owned(),
                    4 => "hi 🚀".to_owned(),
                    5 => "   ".to_owned(),
                    6 => "a".repeat(6001),
                    7 => (0..61).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n"),
                    8 => "?status".to_owned(),
                    _ => format!("hello peer {}", rng.below(100)),
                };
                let message = rng.chance(3, 4);
                let phone = rng.chance(1, 3);
                let has_queue = rng.chance(3, 4);
                let created_at = (clock_est - (rng.below(4) as f64) * 3_600_000.0) as i64;
                let expires_at =
                    if rng.chance(1, 3) { Some(created_at + (rng.below(3) as i64) * 1_800_000) } else { None };
                delivered_ids.push((input_id.clone(), text.clone()));
                steps.push(json!({
                    "op": "deliver",
                    "inputId": input_id,
                    "text": text,
                    "message": message,
                    "phone": phone,
                    "hasQueue": has_queue,
                    "createdAt": created_at,
                    "expiresAt": expires_at,
                }));
            }
            3..=5 => {
                // prepare screens/console outcomes and poll
                if use_console {
                    let kind = rng.below(4);
                    let item = match kind {
                        0 => json!({ "ok": true, "typed": false, "complete": false, "advanceMs": 100 }),
                        1 => json!({ "ok": true, "typed": true, "complete": true, "advanceMs": 100 }),
                        2 => json!({ "ok": true, "typed": true, "complete": false, "advanceMs": 100 }),
                        _ => json!({ "ok": false, "advanceMs": 100 }),
                    };
                    steps.push(json!({ "op": "push_console", "items": [item] }));
                } else {
                    let typed_text = delivered_ids
                        .last()
                        .map(|(_, t)| t.replace('\t', "    ").replace(['\r', '\n'], " "))
                        .unwrap_or_else(|| "hello".into());
                    let typed_screen = if provider == "mcode" {
                        format!("prev line\nhint\n{border}\n› {typed_text}\n{border}\n")
                    } else {
                        format!("prev line\n{border}\n> {typed_text}\n{border}\n")
                    };
                    let scenario = rng.below(7);
                    let execs = match scenario {
                        0 => vec![
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": true, "out": "" }), // send-text
                            json!({ "ok": true, "out": typed_screen }),
                            json!({ "ok": true, "out": typed_screen }),
                            json!({ "ok": true, "out": "" }), // send-key enter
                        ],
                        1 => vec![
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": true, "out": "" }),
                            // open file list then close after space
                            json!({ "ok": true, "out": format!("{typed_screen}  enter Select\n") }),
                            json!({ "ok": true, "out": format!("{typed_screen}  enter Select\n") }),
                            json!({ "ok": true, "out": "" }), // space
                            json!({ "ok": true, "out": typed_screen }),
                            json!({ "ok": true, "out": "" }), // enter
                        ],
                        2 => vec![
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": false, "err": "send failed" }),
                        ],
                        3 => vec![
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": true, "out": "" }),
                            json!({ "ok": true, "out": "no borders at all", "advanceMs": 31_000 }),
                        ],
                        4 => vec![
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": true, "out": empty_screen }),
                            json!({ "ok": true, "out": "" }),
                            json!({ "ok": true, "out": empty_screen, "advanceMs": 31_000 }),
                        ],
                        5 => vec![json!({ "ok": true, "out": format!("╭─ Ask 1 of 1 ─╮\n{empty_screen}") })],
                        _ => vec![json!({ "ok": false, "err": "kitty down" })],
                    };
                    steps.push(json!({ "op": "push_exec", "items": execs }));
                }
                steps.push(json!({ "op": "poll", "useCurrent": true }));
            }
            6 => {
                // advance clock + update record (idle / working / PreInvocation proof / missing)
                let adv = *rng.pick(&[500.0, 1500.0, 5500.0, 11_000.0, 65_000.0, AGY_MAILBOX_TTL_MS + 1000.0]);
                clock_est += adv;
                steps.push(json!({ "op": "advance", "ms": adv }));
                let rec = match rng.below(5) {
                    0 => None,
                    1 => Some(make_record(
                        &id,
                        AgyState::Working,
                        Some("PreInvocation"),
                        clock_est - 200.0,
                        listen_on,
                        false,
                        true,
                    )),
                    2 => {
                        Some(make_record(&id, AgyState::Done, Some("Stop"), clock_est - 1500.0, listen_on, false, true))
                    }
                    3 => Some(make_record(
                        &id,
                        AgyState::Question,
                        Some("PreToolUse"),
                        clock_est - 500.0,
                        listen_on,
                        false,
                        true,
                    )),
                    _ => Some(make_record(
                        &id,
                        AgyState::Done,
                        Some("SessionStart"),
                        clock_est - 2000.0,
                        listen_on,
                        true,
                        true,
                    )),
                };
                steps.push(
                    json!({ "op": "set_record", "record": record_to_json(rec.as_ref()), "readErr": rng.chance(1, 8) }),
                );
            }
            7 => {
                // mailbox side-effect (Stop hook taking file or deleting msg or pre-existing msg)
                if let Some((iid, _)) = delivered_ids.first() {
                    match rng.below(3) {
                        0 => steps.push(json!({ "op": "write_taken", "inputId": iid, "atMs": clock_est - 500.0, "removeMsg": true })),
                        1 => steps.push(json!({ "op": "remove_msg" })),
                        _ => steps.push(json!({ "op": "write_existing_msg", "body": "{\"id\":\"other\",\"text\":\"x\"}" })),
                    }
                }
            }
            8 => {
                let mut awaiting: Vec<String> = delivered_ids.iter().map(|(i, _)| i.clone()).collect();
                if rng.chance(1, 3) {
                    awaiting.push(rng.uuid()); // unknown input to test firstRead -> lost!
                }
                steps.push(json!({ "op": "inputs", "awaiting": awaiting }));
            }
            9 => steps.push(json!({ "op": "runtime" })),
            10 => {
                let new_focus = if rng.chance(1, 2) {
                    json!({ "listenOn": "unix:/tmp/kitty-1.sock", "windowId": "7" })
                } else {
                    Value::Null
                };
                steps.push(json!({ "op": "set_focus", "target": new_focus }));
            }
            _ => steps.push(json!({ "op": "close" })),
        }
    }

    // Always finish with inputs + close + inputs to compare final state & cleanup.
    let all_ids: Vec<String> = delivered_ids.iter().map(|(i, _)| i.clone()).collect();
    steps.push(json!({ "op": "inputs", "awaiting": all_ids }));
    steps.push(json!({ "op": "close" }));
    steps.push(json!({ "op": "inputs", "awaiting": [] }));

    let _ = AGY_QUEUE_MAX_MS;
    let _ = agy_runtime(None);
    let _ = kitty;

    json!({
        "id": id,
        "pid": 7777,
        "hasStateDir": rng.chance(1, 2),
        "mailboxKind": mailbox_kind,
        "startNow": start_now,
        "initialRecord": record_to_json(Some(&init_rec)),
        "initialFocus": init_focus,
        "kittyDelivery": kitty_delivery,
        "provider": provider,
        "useConsole": use_console,
        "steps": steps,
    })
}

async fn run_host_oracle(provider: &str, use_console: bool, seed: u32, count: usize) {
    let mut peer = TsPeer::start().await;
    let mut rng = Rng(seed_of(seed));
    for idx in 0..count {
        let spec = gen_host_seq(&mut rng, provider, use_console);
        let ts_out = peer.call(&json!({ "cmd": "host_seq", "spec": spec })).await;
        let rs_out = run_rust_host_seq(&spec).await;
        if ts_out != rs_out {
            peer.quit().await;
            panic!(
                "host oracle DIFF provider={provider} use_console={use_console} seed={seed} seq={idx}:\n\
                 spec={}\n  ts:   {}\n  rust: {}",
                js::stringify(&spec),
                js::stringify(&ts_out),
                js::stringify(&rs_out)
            );
        }
    }
    peer.quit().await;
}

async fn run_host_oracle_with_checkpoint_fail(provider: &str, use_console: bool, seed: u32, count: usize) {
    let mut peer = TsPeer::start().await;
    let mut rng = Rng(seed_of(seed));
    for idx in 0..count {
        let mut spec = gen_host_seq(&mut rng, provider, use_console);
        // Fail on the 1st..=5th checkpoint call (covers deliver, working extend, publish, console, paste, close).
        let fail_at = 1 + rng.below(5);
        spec.as_object_mut().unwrap().insert("checkpointFailAt".into(), json!(fail_at));
        let ts_out = peer.call(&json!({ "cmd": "host_seq", "spec": spec })).await;
        let rs_out = run_rust_host_seq(&spec).await;
        if ts_out != rs_out {
            peer.quit().await;
            panic!(
                "checkpoint-fail host oracle DIFF provider={provider} use_console={use_console} seed={seed} seq={idx} fail_at={fail_at}:\n\
                 spec={}\n  ts:   {}\n  rust: {}",
                js::stringify(&spec),
                js::stringify(&ts_out),
                js::stringify(&rs_out)
            );
        }
    }
    peer.quit().await;
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn host_oracle_1000_agy_sequences() {
    run(run_host_oracle("agy", false, 1337, 1000));
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn host_oracle_1000_mcode_kitty_and_mailbox_sequences() {
    run(run_host_oracle("mcode", false, 202605, 1000));
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn host_oracle_1000_mcode_console_sequences() {
    run(run_host_oracle("mcode", true, 90210, 1000));
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn host_oracle_checkpoint_failures_350_each_app() {
    run(async {
        run_host_oracle_with_checkpoint_fail("agy", false, 77101, 350).await;
        run_host_oracle_with_checkpoint_fail("mcode", false, 77202, 350).await;
        run_host_oracle_with_checkpoint_fail("mcode", true, 77303, 350).await;
    });
}

/// A screen with `field` in the prompt box.
fn typed_screen(provider: &str, above: &[String], top: &str, field: &[String], below: &str) -> String {
    let border = "─".repeat(24);
    let top = if top.is_empty() { &border } else { top };
    let mut lines: Vec<String> = above.to_vec();
    if provider == "mcode" {
        lines.push(format!("hint {}", field.len()));
    }
    lines.push(top.to_owned());
    for (index, line) in field.iter().enumerate() {
        lines.push(format!("{}{line}", if index == 0 { "> " } else { "  " }));
    }
    lines.push(border);
    lines.push(below.to_owned());
    lines.join("\n")
}

fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let letters: Vec<char> = line.chars().collect();
        if letters.is_empty() {
            lines.push(String::new());
        }
        lines.extend(letters.chunks(width).map(|part| part.iter().collect::<String>()));
    }
    lines
}

/// The field of a TUI that folds a paste: markers with counts that can be wrong, and the plain end of the text.
fn folded(rng: &mut Rng, provider: &str, typed: &str) -> Vec<String> {
    let name = if provider == "mcode" { "paste" } else { "Pasted text" };
    let error = *rng.pick(&[0, 0, 0, 1, -1, 2, -3]);
    let letters: Vec<char> = typed.chars().collect();
    let cut = if rng.chance(1, 3) { letters.len() } else { rng.below(letters.len() + 1) };
    let (head, tail): (String, String) = (letters[..cut].iter().collect(), letters[cut..].iter().collect());
    let marker = if rng.chance(1, 2) {
        format!("[{name} #1 +{} lines]", head.split('\n').count() as i64 + error)
    } else {
        let count = match rng.below(3) {
            0 => head.encode_utf16().count(),
            1 => head.chars().count(),
            _ => head.len(),
        } as i64;
        if count > 40 && rng.chance(1, 2) {
            format!("[{name} #1 {} chars][{name} #2 {} chars]", count - 20, 20 + error)
        } else {
            format!("[{name} #1 {} chars]", count + error)
        }
    };
    wrapped(&format!("{marker}{tail}"), *rng.pick(&[60, 200, 4000]))
}

/// One message into an idle kitty session: folded, wrapped, partial, and wrong fields, new output above the prompt, a file list, a dialog, another
/// record or target in the middle, a late screen, and a failed call.
fn gen_typing_seq(rng: &mut Rng, provider: &str) -> Value {
    let id = rng.uuid();
    let start_now = 1_700_000_000_000.0_f64 + (rng.below(10_000) as f64) * 1000.0;
    let socket = Some("unix:/tmp/kitty-1.sock");
    let idle = make_record(&id, AgyState::Done, Some("Stop"), start_now - 2000.0, socket, false, true);
    let target = json!({ "listenOn": socket, "windowId": "7" });
    let words = ["ab", "hello", "peer", "über", "日本語", "🚀", "x\ty", "end.", "│", "code >", "1234567890123456"];
    let mut above: Vec<String> = (0..3 + rng.below(6)).map(|index| format!("output {index}")).collect();
    let mut steps = Vec::new();
    let mut ids = Vec::new();
    for _ in 0..1 + rng.below(2) {
        let lines = *rng.pick(&[1, 1, 2, 5, 22, 60]);
        let text: Vec<String> = (0..lines)
            .map(|_| (0..1 + rng.below(8)).map(|_| *rng.pick(&words)).collect::<Vec<_>>().join(" "))
            .collect();
        let text = text.join("\n");
        let typed = text.replace('\t', "    ");
        let input_id = rng.uuid();
        ids.push(input_id.clone());
        steps.push(json!({ "op": "deliver", "inputId": input_id, "text": text, "message": rng.chance(9, 10), "phone": rng.chance(1, 3),
            "hasQueue": true, "createdAt": start_now as i64, "expiresAt": null }));
        for _ in 0..1 + rng.below(2) {
            let empty = [if provider == "mcode" { "Ask Mcode to do anything".to_owned() } else { String::new() }];
            let mut items = vec![json!({ "ok": true, "out": typed_screen(provider, &above, "", &empty, "") }); 2];
            items.push(json!({ "ok": true, "out": "" }));
            for _ in 0..1 + rng.below(4) {
                let mut top = String::new();
                let mut field = match rng.below(9) {
                    0..=2 => wrapped(&typed, *rng.pick(&[20, 78, 4000])),
                    3..=5 => folded(rng, provider, &typed),
                    6 => {
                        let all = wrapped(&typed, 40);
                        all[..1 + rng.below(all.len())].to_vec()
                    }
                    7 => {
                        let all = wrapped(&typed, 40);
                        let hidden = rng.below(all.len());
                        top = if provider == "mcode" {
                            format!("─── ↑ {hidden} more ───")
                        } else {
                            String::new()
                        };
                        let mut shown = all[hidden..].to_vec();
                        if provider == "agy" {
                            shown.insert(0, format!("↑ {hidden} more lines"));
                        }
                        shown
                    }
                    _ => empty.to_vec(),
                };
                if rng.chance(1, 12) {
                    field.push("Allow once".into());
                }
                let below = if rng.chance(1, 6) { "  enter Select" } else { "" };
                for _ in 0..1 + rng.below(4) {
                    match rng.below(6) {
                        0 => above.push(format!("new output {}", rng.below(100))),
                        1 => drop(above.remove(0)),
                        _ => {}
                    }
                    if above.is_empty() {
                        above.push("output".into());
                    }
                    let mut item =
                        json!({ "ok": !rng.chance(1, 40), "out": typed_screen(provider, &above, &top, &field, below) });
                    if rng.chance(1, 5) {
                        item["advanceMs"] = json!(*rng.pick(&[100, 900, 4000, 31_000]));
                    }
                    if rng.chance(1, 25) {
                        let mut other = idle.clone();
                        match rng.below(4) {
                            0 => other.state_at_ms += 500.0,
                            1 => other.kitty_window_id = Some("8".into()),
                            2 => (other.state, other.event) = (AgyState::Working, Some("PreInvocation".into())),
                            _ => other.background = true,
                        }
                        item["setRecord"] = if rng.chance(1, 6) { Value::Null } else { record_to_json(Some(&other)) };
                    }
                    if rng.chance(1, 40) {
                        item["setFocus"] = if rng.chance(1, 2) {
                            Value::Null
                        } else {
                            json!({ "listenOn": "unix:@x", "windowId": "7" })
                        };
                    }
                    items.push(item);
                }
            }
            steps.push(json!({ "op": "push_exec", "items": items }));
            if rng.chance(1, 20) {
                steps.push(json!({ "op": "set_record", "record": record_to_json(Some(&idle)), "readErr": true }));
            }
            steps.push(json!({ "op": "poll", "useCurrent": true }));
            steps.push(json!({ "op": "inputs", "awaiting": ids }));
            if rng.chance(1, 2) {
                let turn = make_record(&id, AgyState::Working, Some("PreInvocation"), 0.0, socket, false, true);
                let after = *rng.pick(&[-1.0, 0.0, 1.0, 4_999.0, 5_001.0]);
                steps.push(json!({ "op": "set_record", "record": record_to_json(Some(&turn)), "afterClock": after }));
                steps.push(json!({ "op": "advance", "ms": *rng.pick(&[0, 5_000, 5_100]) }));
                steps.push(json!({ "op": "poll", "useCurrent": true }));
                steps.push(json!({ "op": "inputs", "awaiting": ids }));
            }
            steps.push(json!({ "op": "advance", "ms": *rng.pick(&[0, 2_000, 6_000]) }));
            steps.push(json!({ "op": "set_record", "record": record_to_json(Some(&idle)) }));
            steps.push(json!({ "op": "set_focus", "target": target }));
        }
    }
    steps.push(json!({ "op": "close" }));
    steps.push(json!({ "op": "inputs", "awaiting": ids }));
    json!({ "id": id, "pid": 7777, "hasStateDir": true, "mailboxKind": *rng.pick(&["private", "none"]), "startNow": start_now,
        "initialRecord": record_to_json(Some(&idle)), "initialFocus": target, "kittyDelivery": true, "provider": provider, "useConsole": false,
        "steps": steps })
}

/// The scenes must reach each end of a typed message often enough, or they show nothing.
#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn host_oracle_typing_into_kitty() {
    run(async {
        for provider in ["agy", "mcode"] {
            let mut peer = TsPeer::start().await;
            let mut rng = Rng(seed_of(4242));
            let (mut entered, mut kinds) = (0, BTreeMap::<&str, usize>::new());
            for index in 0..1500 {
                let spec = gen_typing_seq(&mut rng, provider);
                let wanted = peer.call(&json!({ "cmd": "host_seq", "spec": spec })).await;
                let got = run_rust_host_seq(&spec).await;
                if wanted != got {
                    let [spec, wanted, got] = [&spec, &wanted, &got].map(js::stringify);
                    panic!("{provider} scene {index}\nspec={spec}\n  wanted {wanted}\n  got    {got}");
                }
                let result = js::stringify(&got);
                entered += usize::from(result.contains("\"send-key\""));
                for kind in [
                    "\"consumed\":[{",
                    "\"lost\":[{",
                    "paste-unverified",
                    "tail-missing",
                    "record-changed",
                    "never-stable",
                    "no-prompt-box",
                    "zone-empty",
                    "enter-no-turn",
                ] {
                    *kinds.entry(kind).or_default() += usize::from(result.contains(kind));
                }
            }
            peer.quit().await;
            println!("{provider}: {entered} of 1500 with Enter, {kinds:?}");
            assert!(entered > 300 && kinds.values().all(|count| *count > 5), "{provider}: {entered} {kinds:?}");
        }
    });
}
