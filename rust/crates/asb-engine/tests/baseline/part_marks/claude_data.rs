//! The tracker half of tests of `test/claude-data.test.mjs` and `test/claude-remote-data.test.mjs`: turns that a task notification starts, wrap-up
//! questions, and cloud sessions.

use asb_engine::sounds::{InputChange, SoundWatcher};

use super::*;

/// 2026-05-09T04:00:00.000Z
const START: i64 = 1_778_299_200_000;
/// The tail limits: with the second one, each append goes to the kept lifecycle of a large transcript.
const LIMITS: [Option<u64>; 2] = [None, Some(256)];
const AGENT: &str = "kid";

fn event(kind: &str, offset: i64, extra: Value) -> Value {
    with(&json!({ "type": kind, "timestamp": iso(START + offset) }), &extra)
}

fn prompt(offset: i64) -> Value {
    event("user", offset, json!({ "message": { "content": "Continue this work." } }))
}

/// The first record of a resumed child: the message, as a meta record.
fn child_message(offset: i64) -> Value {
    with(&prompt(offset), &json!({ "isMeta": true, "isSidechain": true }))
}

fn work(offset: i64) -> Value {
    let content = json!([{ "type": "tool_use", "id": format!("work{offset}"), "name": "Bash" }]);
    event("assistant", offset, json!({ "message": { "content": content } }))
}

fn end(offset: i64) -> Value {
    event("assistant", offset, json!({ "message": { "stop_reason": "end_turn", "content": "Done." } }))
}

fn notice(offset: i64) -> Value {
    let text = format!("<task-notification><task-id>{AGENT}</task-id><status>completed</status></task-notification>");
    event("user", offset, json!({ "message": { "content": text } }))
}

fn wrap_up(offset: i64, id: &str, extra: Value) -> [Value; 2] {
    let actions = json!([{ "label": "SYNTHETIC_LABEL", "message": "SYNTHETIC_MESSAGE" }]);
    let input = with(&json!({ "recap": "SYNTHETIC_RECAP", "ask": "SYNTHETIC_ASK?", "actions": actions }), &extra);
    let call = json!([{ "type": "tool_use", "id": id, "name": "mcp__ccd_turn__wrap_up", "input": input }]);
    let done = json!([{ "type": "tool_result", "tool_use_id": id, "content": [{ "type": "text", "text": "ok" }] }]);
    [
        event("assistant", offset, json!({ "message": { "stop_reason": "tool_use", "content": call } })),
        event("user", offset + 100, json!({ "message": { "content": done } })),
    ]
}

/// A chat that started a background agent and ended its turn, and the log of the agent.
struct Resumed {
    home: ClaudeHome,
    max_bytes: Option<u64>,
    marks: Marks,
}

impl Resumed {
    fn new(child: &[Value], max_bytes: Option<u64>) -> Self {
        let home = ClaudeHome::new("cli_root");
        let launch =
            json!([{ "type": "tool_use", "id": "launch", "name": "Agent", "input": { "run_in_background": true } }]);
        let launched = json!({ "message": { "content": [{ "type": "tool_result", "tool_use_id": "launch" }] },
            "toolUseResult": { "isAsync": true, "status": "async_launched", "agentId": AGENT } });
        home.append_root(&[
            event("progress", -60_000, json!({ "data": "x".repeat(2048) })),
            prompt(-50_000),
            event("assistant", -49_000, json!({ "message": { "content": launch } })),
            event("user", -48_900, launched),
            end(-48_000),
        ]);
        home.append_child(AGENT, child);
        Self { home, max_bytes, marks: Marks::memory() }
    }

    /// Appends the records and gives `[lifecycleRunning, state]` of a scan with the tail limit.
    fn step(&self, records: &[Value], child: &[Value]) -> Value {
        self.home.append_root(records);
        self.home.append_child(AGENT, child);
        self.home.reader.invalidate(None);
        let scan = FileScan::default();
        let mut load = DesktopLoad::new(&self.home.source, &scan, START as f64);
        load.max_bytes = self.max_bytes.unwrap_or(load.max_bytes);
        let threads = self.home.reader.load_desktop_code_threads(&load).unwrap().threads;
        json!([threads[0].lifecycle_running, fields(&built_of(&threads, START).threads[0], &["state"])[0]])
    }

    async fn observe(&self, offset: i64) -> Row {
        self.home.scan(&self.marks, START + offset).await.1
    }
}

#[test]
fn a_next_task_discard_armed_at_an_idle_chat_covers_the_turn_that_a_delivered_task_notification_starts() {
    run(async {
        for max_bytes in LIMITS {
            let chat = Resumed::new(&[prompt(-48_800), work(-48_500), end(-45_000)], max_bytes);
            assert_eq!(chat.step(&[], &[]), json!([false, "idle"]), "{max_bytes:?}");
            let mut idle = chat.observe(0).await;
            chat.marks.discard(&mut idle, true, true).await.unwrap();
            assert_eq!(fields(&idle, &["discardResult"]), json!([true]), "{max_bytes:?}");
            assert_eq!(chat.step(&[notice(-44_000)], &[]), json!([true, "working"]), "{max_bytes:?}");
            assert_eq!(fields(&chat.observe(0).await, &["discardResult"]), json!([true]), "{max_bytes:?}");
            assert_eq!(chat.step(&[end(-43_000)], &[]), json!([false, "idle"]), "{max_bytes:?}");
            assert_eq!(
                fields(&chat.observe(0).await, &["discardResult", "completionAttention", "unread", "pending"]),
                json!([false, false, false, false]),
                "{max_bytes:?}"
            );
        }
    });
}

#[test]
fn a_discard_armed_while_a_background_agent_runs_survives_the_reply_to_its_task_notification() {
    run(async {
        for max_bytes in LIMITS {
            for reply in [&[end(-43_000)][..], &[work(-43_500), end(-43_000)]] {
                let chat = Resumed::new(&[prompt(-48_800), work(-48_500)], max_bytes);
                assert_eq!(chat.step(&[], &[]), json!([true, "working"]), "{max_bytes:?}");
                let mut armed = chat.observe(0).await;
                chat.marks.discard(&mut armed, true, false).await.unwrap();
                assert_eq!(chat.step(&[notice(-44_000)], &[end(-45_000)]), json!([true, "working"]), "{max_bytes:?}");
                assert_eq!(fields(&chat.observe(0).await, &["discardResult"]), json!([true]), "{max_bytes:?}");
                assert_eq!(chat.step(reply, &[]), json!([false, "idle"]), "{max_bytes:?}");
                assert_eq!(
                    fields(&chat.observe(0).await, &["unread", "pending"]),
                    json!([false, false]),
                    "{} {max_bytes:?}",
                    reply.len()
                );
            }
        }
    });
}

#[test]
fn a_wrap_up_ask_after_the_mute_start_breaks_the_mute_blocked_or_not_and_a_prompt_after_it_clears_it() {
    run(async {
        let chat = Resumed::new(&[child_message(-48_900), work(-48_500)], None);
        chat.home.reader.use_question_text(true);
        chat.observe(0).await;
        // The mute starts now; the question comes later.
        let mut row = chat.observe(0).await;
        chat.marks.mute(&mut row, Some(START + HOUR), START).await;
        let names = ["muted", "state", "questionPending", "questionAttention", "pending"];
        // An ask without `blocked` after the mute start: the row works, and the ask breaks through.
        assert_eq!(chat.step(&wrap_up(4_000, "wrap", json!({})), &[])[1], "working");
        assert_eq!(fields(&chat.observe(5_000).await, &names), json!([true, "working", true, true, true]));
        // A blocked ask after the mute start breaks through, too.
        assert_eq!(chat.step(&wrap_up(9_000, "wrap2", json!({ "blocked": true })), &[])[1], "waiting");
        assert_eq!(fields(&chat.observe(10_000).await, &names), json!([true, "waiting", true, true, true]));
        // The next prompt clears the ask: no card and no attention.
        assert_eq!(chat.step(&[prompt(14_000)], &[]), json!([true, "working"]));
        let (thread, answered) = chat.home.scan(&chat.marks, START + 15_000).await;
        assert_eq!(fields(&answered, &["questionPending", "questionAttention"]), json!([false, false]));
        assert!(thread.pending_tools.is_empty());
    });
}

#[test]
fn a_kept_ask_on_a_peer_turn_keeps_its_attention_while_the_turn_works_with_one_sound_for_the_same_ask() {
    run(async {
        let home = ClaudeHome::new("cli_root");
        home.reader.use_question_text(true);
        home.append_root(&[prompt(-50_000)]);
        let marks = Marks::memory();
        let played: Rc<RefCell<Vec<Sound>>> = Rc::default();
        let play = played.clone();
        let mut watcher = SoundWatcher::new(move |sound| play.borrow_mut().push(sound), || true);
        let mut scan = async |offset: i64| {
            let (thread, row) = home.scan(&marks, START + offset).await;
            watcher.update([&row], false);
            (thread, row)
        };
        let names = ["state", "questionPending", "questionAttention", "pending"];
        let question = Sound::Input(InputChange::Question);
        scan(-45_000).await;
        assert!(played.borrow().is_empty());
        // The ask, then a peer turn that works: the card and the attention stay, and the ask sounds once.
        let origin = json!({ "kind": "peer", "name": "assistant", "body": "Hello." });
        let peer = event("user", -30_000, json!({ "origin": origin, "message": { "content": "A peer message." } }));
        home.append_root(&[&wrap_up(-40_000, "wrap", json!({}))[..], &[peer]].concat());
        let (thread, observed) = scan(0).await;
        assert_eq!(fields(&observed, &names), json!(["working", true, true, true]));
        assert_eq!(sounds_of(&observed), [question]);
        assert_eq!(*played.borrow(), [question]);
        assert_eq!(home.reader.next_step_question(&thread).unwrap().ask.to_string_lossy(), "SYNTHETIC_ASK?");
        // The turn ends with no wrap-up: the row is Waiting again with the same ask, and the ask does not sound again.
        home.append_root(&[end(-25_000)]);
        let (_, ended) = scan(0).await;
        assert_eq!(fields(&ended, &names), json!(["waiting", true, true, true]));
        scan(0).await;
        assert_eq!(*played.borrow(), [question]);
    });
}

#[cfg(unix)]
mod remote {
    use asb_core::claude::remote::RemoteReader;
    use asb_core::platform::Platform::Linux;
    use base64::Engine as _;
    use base64::prelude::BASE64_STANDARD;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::super::*;

    const WATCH: &str = "1/0/https://claude.ai/v1/code/sessions/watch";
    /// The name that the Chromium cache gives this key.
    const WATCH_FILE: &str = "2f3b12965b140604_0";

    struct Cloud {
        folder: TempDir,
        reader: RemoteReader,
        marks: Marks,
    }

    impl Cloud {
        fn new() -> Self {
            let folder = temp();
            fs::create_dir_all(at(&folder, "Cache/Cache_Data")).unwrap();
            Self { folder, reader: RemoteReader::default(), marks: Marks::memory() }
        }

        /// Writes the cache of one session, then scans it.
        async fn scan(&self, extra: Value, now_ms: i64) -> Row {
            let row = with(
                &json!({ "id": "cse_01Example", "title": "Remote task", "created_at": iso(NOW - 10_000),
                    "updated_at": iso(NOW), "last_event_at": iso(NOW), "environment_kind": "bridge",
                    "connection_status": "connected", "status": "active", "worker_status": "running", "unread": true }),
                &extra,
            );
            let cursor = BASE64_STANDARD.encode((i128::from(now_ms) * 1_000_000).to_string());
            let body = format!("event: added\ndata: {row}\n\nevent: sync\nid: {cursor}\ndata: {{}}\n\n");
            let mut entry = 0xfcfb_6d1b_a772_5c30_u64.to_le_bytes().to_vec();
            entry.extend(5_u32.to_le_bytes());
            entry.extend((WATCH.len() as u32).to_le_bytes());
            entry.extend([0; 8]);
            entry.extend(WATCH.as_bytes());
            let mut encoder = GzEncoder::new(entry, Compression::default());
            encoder.write_all(body.as_bytes()).unwrap();
            let mut entry = encoder.finish().unwrap();
            let headers = b"HTTP/1.1 200 OK\0";
            let magic = 0xf4fa_6f45_970d_41d8_u64.to_le_bytes();
            entry.extend(magic);
            entry.extend([0; 16]);
            entry.extend(headers);
            entry.extend([7; 32]);
            entry.extend(magic);
            entry.extend(2_u32.to_le_bytes());
            entry.extend([0; 4]);
            entry.extend((headers.len() as u32).to_le_bytes());
            entry.extend([0; 4]);
            let file = at(&self.folder, &format!("Cache/Cache_Data/{WATCH_FILE}"));
            fs::write(&file, entry).unwrap();
            asb_core::safe_file::set_file_time(&file, now_ms).unwrap();
            let app_dir = self.folder.path().to_str().unwrap();
            let load = self.reader.load(app_dir, Linux, &FileScan::default(), now_ms as f64).unwrap();
            self.marks.scan_board(built_of(&load.threads, now_ms)).await.threads.remove(0)
        }
    }

    #[test]
    fn remote_discard_uses_explicit_successful_ends_clears_generic_idle_and_exposes_missed_run_limits() {
        run(async {
            for (bucket, is_pending) in
                [("completed", false), ("review_ready", false), ("generic", true), ("failed", true)]
            {
                let cloud = Cloud::new();
                let mut first = cloud.scan(json!({}), NOW).await;
                cloud.marks.discard(&mut first, true, false).await.unwrap();
                let status = if bucket == "failed" { "failed" } else { "active" };
                let end = json!({ "worker_status": "idle", "status": status, "status_bucket": bucket,
                    "last_event_at": iso(NOW + 10) });
                let ended = cloud.scan(end, NOW + 10).await;
                assert_eq!(
                    fields(&ended, &["discardResult", "nativeUnread", "pending"]),
                    json!([false, true, is_pending]),
                    "{bucket}"
                );
                assert_eq!(cloud.marks.record_of(ended.text(key::ID), &["discard"]), json!([0]), "{bucket}");
            }
            let cloud = Cloud::new();
            let mut first = cloud.scan(json!({}), NOW).await;
            cloud.marks.discard(&mut first, true, false).await.unwrap();
            let running = cloud.scan(json!({ "last_event_at": iso(NOW + 10) }), NOW + 10).await;
            assert_eq!(fields(&running, &["discardResult"]), json!([true]));
        });
    }

    #[test]
    fn remote_next_task_discard_keeps_on_a_generic_idle_follows_working_and_discards_an_explicit_successful_end() {
        run(async {
            let cloud = Cloud::new();
            let idle = json!({ "unread": false, "worker_status": "idle", "status_bucket": "generic" });
            let mut first = cloud.scan(idle.clone(), NOW).await;
            assert_eq!(fields(&first, &["state"]), json!(["idle"]));
            cloud.marks.discard(&mut first, true, true).await.unwrap();
            assert_eq!(fields(&first, &["discardResult"]), json!([true]));
            assert_eq!(fields(&cloud.scan(idle.clone(), NOW + 5).await, &["discardResult"]), json!([true]));
            let started = json!({ "unread": false, "last_event_at": iso(NOW + 10) });
            let working = cloud.scan(started, NOW + 10).await;
            assert_eq!(fields(&working, &["state", "discardResult"]), json!(["working", true]));
            let end = json!({ "status_bucket": "completed", "unread": true, "last_event_at": iso(NOW + 20) });
            let ended = cloud.scan(with(&idle, &end), NOW + 20).await;
            assert_eq!(
                fields(&ended, &["state", "discardResult", "pending", "unread"]),
                json!(["idle", false, false, false])
            );
            assert_eq!(cloud.marks.record_of(ended.text(key::ID), &["discard"]), json!([0]));
        });
    }
}
