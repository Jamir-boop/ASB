//! The chat route of each app and of the rows of other machines: `asb-server.test.mjs`, `agy-chat.test.mjs`, `pi-chat.test.mjs`, `mcode-chat.test.mjs`,
//! `opencode-chat.test.mjs`, `codex-chat-wiring.test.mjs`, and `phone-members.test.mjs`.

use std::fs;
use std::path::Path;

use asb_core::chat::page::valid_chat_reply;
use asb_core::uri::encode_component;
use asb_engine::group::MemberChat;

use super::messages::{device, hello};
use super::*;

const SESSION: &str = "00000000-0000-4000-8000-000000000042";
const MISSING: &str = "00000000-0000-4000-8000-000000000099";
const MEMBER: &str = "m:0123456789abcdef:claude-desktop-code:local_x";
const PEER_PATH: &str = "/peer/v1/chat?threadId=claude-desktop-code%3Alocal_x";
/// 2026-11-01T00:00:00Z
const START: i64 = 1_793_491_200_000;

fn no_chat() -> (u16, String) {
    (404, "No chat for this session.".to_owned())
}

fn invalid_cursor() -> (u16, String) {
    (400, "Invalid chat cursor.".to_owned())
}

fn at_second(second: i64) -> String {
    format!("2026-11-01T00:00:{second:02}.000Z")
}

fn lines(records: &[Value]) -> String {
    records.iter().map(|record| format!("{record}\n")).collect()
}

fn write(path: &str, content: impl AsRef<[u8]>) {
    fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// An engine whose home is this folder.
async fn start(folder: &TempDir, threads: Value) -> Engine {
    let home = at(folder, "").trim_end_matches('/').to_owned();
    let engine = setup("group", threads).start_with(|_, options| options.home = home).await;
    engine.fakes.turn("sendText", true);
    engine
}

/// The roles and the texts, or the names of the tools.
fn turns(body: &Value) -> Vec<(&str, &str)> {
    let turns = body["turns"].as_array().unwrap().iter();
    turns.map(|turn| (str(&turn["role"]), str(turn.get("text").unwrap_or(&turn["name"])))).collect()
}

impl Engine {
    async fn chat(&self, row: &str, query: &str) -> Answer {
        self.get(&format!("/api/threads/{}/chat{query}", encode_component(row))).await
    }

    /// The body of a good chat.
    async fn chat_of(&self, row: &str, query: &str) -> Value {
        let answer = self.chat(row, query).await;
        assert_eq!(answer.status, 200, "{answer:?}");
        let body = answer.json();
        assert!(valid_chat_reply(&body.clone().into()), "{body}");
        assert_eq!((&body["api"], &body["threadId"]), (&json!(1), &json!(row)));
        body
    }

    async fn member_chat(&self, row: &str, tools: bool) -> (u16, Value) {
        let chat = MemberChat { thread_id: row.to_owned(), tools, before: None, limit: None };
        let reply = self.server.chat_member(chat).await.unwrap();
        (reply.status, reply.body.to_value())
    }
}

fn claude_records() -> Vec<Value> {
    let tool = json!({ "type": "tool_use", "id": "b1", "name": "Bash", "input": { "command": "echo MADEUP", "description": "Made-up check" } });
    vec![
        json!({ "type": "user", "timestamp": at_second(1), "message": { "content": "Made-up prompt." } }),
        json!({ "type": "assistant", "timestamp": at_second(2), "message": { "id": "m1", "content": [{ "type": "text", "text": "Made-up reply." }, tool] } }),
        json!({ "type": "user", "timestamp": at_second(3), "message": { "content": [{ "type": "tool_result", "tool_use_id": "b1", "content": "Made-up result" }] } }),
    ]
}

fn claude_row(id: &str, session_id: &str) -> Value {
    json!({
        "id": id, "provider": "claude-desktop-code", "sourceId": "claude-desktop-code", "externalId": session_id,
        "hidden": { "cliSessionIds": [session_id] },
    })
}

/// `asb-server.test.mjs` 757
#[test]
fn the_chat_route_gives_the_contract_body_for_a_local_claude_desktop_code_row_and_the_contract_404_for_every_other_row()
{
    run(async {
        let folder = short_folder();
        let file = at(&folder, &format!("projects/synthetic-project/{SESSION}.jsonl"));
        let records = claude_records();
        write(&file, lines(&records));
        let id = &*format!("claude-desktop-code:local_{SESSION}");
        let engine = start(
            &folder,
            json!([
                claude_row(id, SESSION),
                claude_row("cli:other", SESSION),
                { "id": "cli:no-ids", "provider": "claude-desktop-code", "externalId": SESSION, "surface": "cli" },
                { "id": "codex:one", "provider": "codex", "externalId": "one", "sourceId": "codex" },
                { "id": "m:0123456789abcdef:one", "provider": "claude-desktop-code", "remote": true },
                claude_row("claude-desktop-code:missing", MISSING),
            ]),
        )
        .await;
        let source = json!({ "id": "claude-desktop-code", "provider": "claude-desktop-code", "projectsDir": at(&folder, "projects") });
        engine.reply_to("readSources", json!([source]));
        let user = json!({ "role": "user", "text": "Made-up prompt.", "atMs": START + 1000, "cut": false });
        let reply = json!({ "role": "assistant", "text": "Made-up reply.", "atMs": START + 2000, "cut": false });
        let tool =
            json!({ "role": "tool", "name": "Bash", "label": "Made-up check", "state": "done", "atMs": START + 2000 });
        let newest = engine.chat_of(id, "?limit=1").await;
        assert_eq!((&newest["turns"], &newest["more"]), (&json!([reply]), &json!(true)));
        let before = format!("?before={}", encode_component(str(&newest["older"])));
        let wanted = |turns: Value| json!({ "api": 1, "threadId": id, "more": false, "turns": turns });
        assert_eq!(engine.chat_of(id, &before).await, wanted(json!([user])));
        assert_eq!(engine.chat_of(id, "").await, wanted(json!([user, reply])));
        assert_eq!(engine.chat_of(id, "?tools=1").await, wanted(json!([user, reply, tool])));
        let cli = engine.chat_of("cli:other", "").await;
        assert_eq!(turns(&cli), [("user", "Made-up prompt."), ("assistant", "Made-up reply.")]);
        for row in ["codex:one", "m:0123456789abcdef:one", "claude-desktop-code:missing", "unknown-id", "cli:no-ids"] {
            assert_eq!(engine.chat(row, "").await.error(), no_chat(), "{row}");
        }
        for query in [
            "limit=0",
            "limit=31",
            "limit=05",
            "limit=",
            "limit=1&limit=2",
            "limit=1&extra=1",
            "extra=1",
            "tools=0",
            "tools=2",
            "tools=",
            "tools=1&tools=1",
            "tools=1&extra=1",
        ] {
            assert_eq!(engine.chat(id, &format!("?{query}")).await.status, 400, "{query}");
        }
        let limited = engine.chat_of(id, "?limit=1&tools=1").await;
        assert_eq!(turns(&limited).last(), Some(&("tool", "Bash")));
        let path = format!("/api/threads/{}/chat", encode_component(id));
        assert_eq!(engine.post(&path, &json!({})).await.status, 405);
        assert_eq!(engine.get_with(&path, &[("origin", "https://example.com")]).await.status, 403);
        // The line of the cursor is gone.
        write(&file, lines(&records[..1]));
        assert_eq!(engine.chat(id, &before).await.error(), invalid_cursor());
    });
}

/// Not in 1.26.0, which gave a tag only to the chats of Codex and agy.
#[test]
fn an_unchanged_claude_chat_gives_a_304_a_new_turn_a_new_tag_and_an_older_page_has_no_tag() {
    run(async {
        let folder = short_folder();
        let file = at(&folder, &format!(".claude/projects/made-up/{SESSION}.jsonl"));
        let mut records = claude_records();
        write(&file, lines(&records));
        let engine = start(&folder, json!([claude_row("one", SESSION)])).await;
        let chat = async |query: &str, tag: &str| {
            engine.get_with(&format!("/api/threads/one/chat{query}"), &[("if-none-match", tag)]).await
        };
        let first = chat("?limit=1", "").await;
        let tag = first.header("etag").unwrap();
        let same = chat("?limit=1", tag).await;
        assert_eq!((same.status, same.header("etag"), &*same.body), (304, Some(tag), ""));
        let before = format!("?limit=1&before={}", encode_component(str(&first.json()["older"])));
        let older = chat(&before, tag).await;
        assert_eq!((older.status, older.header("etag")), (200, None));
        assert_eq!(turns(&older.json()), [("user", "Made-up prompt.")]);
        records.push(json!({ "type": "user", "timestamp": at_second(4), "message": { "content": "A new turn." } }));
        write(&file, lines(&records));
        let changed = chat("?limit=1", tag).await;
        assert_eq!((changed.status, turns(&changed.json())), (200, vec![("user", "A new turn.")]));
        assert!(changed.header("etag").is_some_and(|new_tag| new_tag != tag));
        fs::remove_file(&file).unwrap();
        let gone = chat("", tag).await;
        assert_eq!((gone.header("etag"), gone.error()), (None, no_chat()));
    });
}

/// `asb-server.mjs` 1710: a source without its own folder has the one of Claude.
#[test]
fn a_claude_row_without_a_folder_of_its_source_reads_the_default_projects_folder() {
    run(async {
        let folder = short_folder();
        write(&at(&folder, &format!(".claude/projects/made-up/{SESSION}.jsonl")), lines(&claude_records()));
        let engine = start(&folder, json!([claude_row("one", SESSION)])).await;
        for sources in [json!([]), json!([{ "id": "claude-desktop-code", "provider": "claude-desktop-code" }])] {
            engine.reply_to("readSources", sources);
            assert_eq!(turns(&engine.chat_of("one", "").await).len(), 2);
        }
    });
}

/// `agy-chat.test.mjs` 289
#[test]
fn the_server_gives_the_chat_of_an_agy_row_with_tools_an_etag_and_the_member_chat_and_a_404_without_a_path() {
    run(async {
        let folder = short_folder();
        let id = "9d482c79-a221-41ba-96c9-1c571ac0565b";
        let file = at(&folder, &format!(".gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript.jsonl"));
        let prompt = "<USER_REQUEST>Server prompt.</USER_REQUEST>\n<ADDITIONAL_METADATA>NO_LEAK</ADDITIONAL_METADATA>";
        let user = json!({ "step_index": 1, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE", "created_at": at_second(1), "content": prompt });
        let calls = json!([{ "name": "read_file", "args": { "Path": "NO_ARGS" } }]);
        let model = json!({
            "step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": at_second(2),
            "thinking": "NO_THINK", "content": "Server reply.", "tool_calls": calls,
        });
        write(&file, lines(&[user, model]));
        let row = json!({ "id": "agy:one", "provider": "antigravity", "externalId": id, "chat": true, "hidden": { "agyTranscriptPath": file } });
        let bare = json!({ "id": "agy:two", "provider": "antigravity", "externalId": MISSING });
        let engine = start(&folder, json!([row, bare])).await;
        assert!(!engine.get("/api/dashboard").await.body.contains(&file));
        let body = engine.chat_of("agy:one", "").await;
        assert_eq!(turns(&body), [("user", "Server prompt."), ("assistant", "Server reply.")]);
        assert!(!["NO_LEAK", "NO_THINK", "NO_ARGS"].iter().any(|marker| body.to_string().contains(marker)));
        let first = engine.chat("agy:one", "").await;
        let tag = first.header("etag").unwrap();
        let path = "/api/threads/agy%3Aone/chat";
        let same = engine.get_with(path, &[("if-none-match", tag)]).await;
        assert_eq!((same.status, same.header("etag"), &*same.body), (304, Some(tag), ""));
        let tools = engine.chat_of("agy:one", "?tools=1").await;
        let tool =
            json!({ "role": "tool", "name": "read_file", "label": "read_file", "state": "done", "atMs": START + 2000 });
        assert_eq!(tools["turns"][2], tool);
        let member = engine.member_chat("agy:one", true).await;
        assert_eq!((member.0, member.1["turns"].as_array().unwrap().len()), (200, 3));
        assert_eq!(engine.chat("agy:two", "").await.error(), no_chat());
        assert_eq!(engine.member_chat("agy:two", true).await, (404, json!({ "error": "Thread not found" })));
    });
}

/// `pi-chat.test.mjs` 53 and `mcode-chat.test.mjs` 51
#[test]
fn the_server_reads_a_local_pi_or_mcode_row_and_never_sends_the_path_of_its_file() {
    run(async {
        let folder = short_folder();
        let content = json!([{ "type": "text", "text": "Running it." }, { "type": "toolCall", "id": "t1", "name": "bash", "arguments": {} }]);
        let messages = [
            json!({ "role": "user", "content": "Check the build.", "timestamp": at_second(1) }),
            json!({ "role": "assistant", "stopReason": "toolUse", "content": content, "timestamp": at_second(2) }),
            json!({ "role": "assistant", "stopReason": "stop", "content": [{ "type": "text", "text": "It passes." }], "timestamp": at_second(5) }),
        ];
        let (pi, mcode) = (at(&folder, "pi/session.jsonl"), at(&folder, "mcode/messages.jsonl"));
        let numbered = || messages.iter().enumerate();
        let entry = |(number, message): (usize, &Value)| json!({ "type": "message", "id": format!("m{number}"), "parentId": null, "timestamp": message["timestamp"], "message": message });
        write(&pi, lines(&numbered().map(entry).collect::<Vec<_>>()) + "{\"type\":\"message\",\"mes");
        let entry = |(number, message): (usize, &Value)| json!({ "message_id": format!("m{number}"), "turn_id": "turn-1", "message": message });
        write(&mcode, lines(&numbered().map(entry).collect::<Vec<_>>()) + "{\"message_id\":\"broken\",\"mes");
        let rows = json!([
            { "id": "pi:one", "provider": "pi", "externalId": "one", "chat": true, "hidden": { "piSessionFile": pi } },
            { "id": "mcode:one", "provider": "mcode", "externalId": "one", "chat": true, "hidden": { "mcodeHistoryFile": mcode } },
        ]);
        let engine = start(&folder, rows).await;
        let board = engine.get("/api/dashboard").await.body;
        for (id, file) in [("pi:one", &pi), ("mcode:one", &mcode)] {
            assert!(!board.contains(file));
            let body = engine.chat_of(id, "?tools=1").await;
            assert!(!body.to_string().contains(file));
            let texts = [
                ("user", "Check the build."),
                ("assistant", "Running it."),
                ("tool", "bash"),
                ("assistant", "It passes."),
            ];
            assert_eq!(turns(&body), texts, "{id}");
            assert_eq!(engine.member_chat(id, true).await, (200, body));
        }
    });
}

fn open_code_database(file: &str) {
    fs::create_dir_all(Path::new(file).parent().unwrap()).unwrap();
    let sql = format!(
        "create table session_message (id text, session_id text, type text, seq integer, time_created integer, time_updated integer, data text);
         create table session_part (session_id text, message_id text, type text, time_created integer, data text);
         insert into session_message values ('m1', 'ses_abcdef', 'user', 1, {0}, {0}, '{{\"text\":\"A prompt.\"}}');",
        START + 1000
    );
    rusqlite::Connection::open(file).unwrap().execute_batch(&sql).unwrap();
}

/// `opencode-chat.test.mjs` 205 and 240
#[test]
fn the_open_code_chat_route_reads_its_own_database_and_gives_404_for_a_missing_one_and_a_row_with_no_folder() {
    run(async {
        let folder = short_folder();
        let row = |id: &str, hidden: Value| json!({ "id": id, "provider": "opencode", "externalId": "ses_abcdef", "chat": true, "hidden": hidden });
        let dir = json!({ "sourceDir": at(&folder, "opencode") });
        let mut archived = row("archived", dir.clone());
        archived["archived"] = true.into();
        let engine = start(&folder, json!([row("one", dir), row("bare", json!({})), archived])).await;
        for id in ["one", "bare"] {
            assert_eq!(engine.chat(id, "").await.error(), no_chat());
        }
        open_code_database(&at(&folder, "opencode/opencode.db"));
        for id in ["one", "archived"] {
            assert_eq!(turns(&engine.chat_of(id, "").await), [("user", "A prompt.")]);
        }
        assert_eq!(engine.chat("bare", "").await.error(), no_chat());
        assert!(!engine.get("/api/dashboard").await.body.contains(&at(&folder, "")));
    });
}

fn codex_user(second: i64, text: &str) -> Value {
    json!({ "type": "event_msg", "timestamp": at_second(second), "payload": { "type": "user_message", "message": text } })
}

fn codex_agent(second: i64, text: &str) -> Value {
    json!({ "type": "event_msg", "timestamp": at_second(second), "payload": { "type": "agent_message", "message": text } })
}

fn compress(text: &str) -> Vec<u8> {
    zstd::encode_all(text.as_bytes(), 3).unwrap()
}

fn codex_row(folder: &TempDir, id: &str) -> Value {
    json!({ "id": id, "provider": "codex", "externalId": SESSION, "chat": true, "hidden": { "sourceDir": at(folder, "codex") } })
}

fn seed_codex(folder: &TempDir, id: &str, rollout: &str) {
    let file = at(folder, "codex/state_5.sqlite");
    fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
    let database = rusqlite::Connection::open(file).unwrap();
    database
        .execute_batch("create table if not exists threads (id text, rollout_path text); delete from threads;")
        .unwrap();
    database.execute("insert into threads values (?1, ?2)", [id, rollout]).unwrap();
}

/// `codex-chat-wiring.test.mjs` 119, 150, and 171
#[test]
fn the_codex_chat_route_reads_the_rollout_and_gives_404_for_a_missing_row_a_remote_cache_row_and_a_corrupt_file() {
    run(async {
        let folder = short_folder();
        let (plain, packed) = (at(&folder, "codex/sessions/one.jsonl"), at(&folder, "codex/sessions/one.jsonl.zst"));
        let mut cache = codex_row(&folder, "cache");
        cache["remoteCache"] = true.into();
        let bare = json!({ "id": "bare", "provider": "codex", "externalId": SESSION, "chat": true });
        let engine = start(&folder, json!([codex_row(&folder, "one"), cache, bare])).await;
        let text = lines(&[codex_user(1, "A prompt."), codex_agent(2, "A reply.")]);
        write(&plain, &text);
        seed_codex(&folder, MISSING, &plain);
        for id in ["one", "cache", "bare"] {
            assert_eq!(engine.chat(id, "").await.error(), no_chat(), "{id}");
        }
        seed_codex(&folder, SESSION, &packed);
        write(&packed, "not-read");
        assert_eq!(engine.chat("one", "").await.error(), no_chat());
        seed_codex(&folder, SESSION, &plain);
        let wanted = [("user", "A prompt."), ("assistant", "A reply.")];
        assert_eq!(turns(&engine.chat_of("one", "").await), wanted);
        // Codex compressed the log, and the database still has the old path.
        fs::remove_file(&plain).unwrap();
        write(&packed, compress(&text));
        assert_eq!(turns(&engine.chat_of("one", "").await), wanted);
        for id in ["cache", "bare"] {
            assert_eq!(engine.chat(id, "").await.error(), no_chat(), "{id}");
        }
        assert!(!engine.get("/api/dashboard").await.body.contains(&at(&folder, "")));
    });
}

/// `codex-chat-wiring.test.mjs` 350
#[test]
fn the_codex_chat_route_gives_an_etag_a_304_for_the_same_tag_and_a_200_for_a_change_or_the_query() {
    run(async {
        let folder = short_folder();
        let plain = at(&folder, "codex/sessions/one.jsonl");
        let packed = format!("{plain}.zst");
        let mut records = vec![codex_user(1, "A prompt."), codex_agent(2, "A reply.")];
        write(&packed, compress(&lines(&records)));
        seed_codex(&folder, SESSION, &plain);
        let engine = start(&folder, json!([codex_row(&folder, "one")])).await;
        let chat = async |query: &str, tag: &str| {
            engine.get_with(&format!("/api/threads/one/chat{query}"), &[("if-none-match", tag)]).await
        };
        let first = chat("", "").await;
        let tag = first.header("etag").unwrap().to_owned();
        assert!(tag.starts_with("W/\"") && tag.ends_with("-30-0\"") && tag.len() == 31, "{tag}");
        assert!(!first.body.contains(&plain) && !tag.contains(SESSION));
        let same = chat("", &tag).await;
        assert_eq!((same.status, same.header("etag"), &*same.body), (304, Some(&*tag), ""));
        records.push(codex_user(3, "A third prompt."));
        write(&packed, compress(&lines(&records)));
        let changed = chat("", &tag).await;
        let new_tag = changed.header("etag").unwrap();
        assert_eq!((changed.status, turns(&changed.json()).len()), (200, 3));
        assert_ne!(new_tag, tag);
        for (query, end) in [("?limit=1", "-1-0\""), ("?tools=1", "-30-1\"")] {
            let other = chat(query, new_tag).await;
            assert_eq!(other.status, 200);
            assert!(other.header("etag").unwrap().ends_with(end), "{query}");
        }
    });
}

/// `codex-chat-wiring.test.mjs` 393
#[test]
fn codex_cursors_survive_appends_but_reject_bad_replaced_or_truncated_rollouts() {
    run(async {
        let folder = short_folder();
        let file = at(&folder, "codex/sessions/one.jsonl");
        let records: Vec<Value> = (1..=80).map(|number| codex_user(1, &format!("Turn {number}"))).collect();
        write(&file, lines(&records[..75]));
        seed_codex(&folder, SESSION, &file);
        let engine = start(&folder, json!([codex_row(&folder, "one")])).await;
        let first = engine.chat("one", "").await;
        let tag = first.header("etag").unwrap();
        let before = format!("?before={}", encode_component(str(&first.json()["older"])));
        let mut log = fs::OpenOptions::new().append(true).open(&file).unwrap();
        std::io::Write::write_all(&mut log, lines(&records[75..]).as_bytes()).unwrap();
        let newest = engine.get_with("/api/threads/one/chat", &[("if-none-match", tag)]).await;
        assert_ne!(newest.header("etag"), Some(tag));
        assert_eq!(turns(&newest.json()).last(), Some(&("user", "Turn 80")));
        let path = format!("/api/threads/one/chat{before}");
        let older = engine.get_with(&path, &[("if-none-match", tag)]).await;
        let body = older.json();
        let page = turns(&body);
        assert_eq!((older.status, older.header("etag")), (200, None));
        assert_eq!((page[0].1, page.last().unwrap().1), ("Turn 16", "Turn 45"));
        for query in ["?before=bad", "?before=%0A", "?before=a&before=b"] {
            assert_eq!(engine.chat("one", query).await.error(), invalid_cursor(), "{query}");
        }
        // Windows refuses a new length through a handle that can only append.
        drop(log);
        let shorter = fs::OpenOptions::new().write(true).open(&file).unwrap();
        shorter.set_len(lines(&records[..74]).len().try_into().unwrap()).unwrap();
        drop(shorter);
        assert_eq!(engine.chat("one", &before).await.error(), invalid_cursor());
        write(&format!("{file}.new"), lines(&records[..75]));
        fs::rename(format!("{file}.new"), &file).unwrap();
        assert_eq!(engine.chat("one", &before).await.error(), invalid_cursor());
    });
}

/// `phone-members.test.mjs` 356 and 421. The shape of a reply has its tests in asb-core.
#[test]
fn the_member_chat_answers_a_local_row_only_and_gives_the_tool_items_when_asked() {
    run(async {
        let folder = short_folder();
        write(&at(&folder, &format!(".claude/projects/made-up/{SESSION}.jsonl")), lines(&claude_records()));
        let mut remote = claude_row("remote", SESSION);
        remote["remote"] = true.into();
        let codex = json!({ "id": "codex:one", "provider": "codex", "externalId": "one" });
        let engine = start(&folder, json!([claude_row("one", SESSION), remote, codex])).await;
        let (status, body) = engine.member_chat("one", false).await;
        assert_eq!((status, &body["threadId"], &body["more"]), (200, &json!("one"), &json!(false)));
        let texts = [("user", "Made-up prompt."), ("assistant", "Made-up reply."), ("tool", "Bash")];
        assert_eq!(turns(&body), texts[..2]);
        let (_, body) = engine.member_chat("one", true).await;
        assert_eq!(turns(&body), texts);
        assert!(!body.to_string().contains("MADEUP"));
        for id in ["unknown-id", "remote"] {
            assert_eq!(engine.member_chat(id, true).await, (404, json!({ "error": "Thread not found" })), "{id}");
        }
        assert_eq!(
            engine.member_chat("codex:one", false).await,
            (404, json!({ "error": "No chat for this session." }))
        );
    });
}

fn member_row() -> Value {
    json!({
        "id": MEMBER, "machineId": "0123456789abcdef", "provider": "claude-desktop-code", "surface": "app", "remote": true,
        "chat": true, "canMessage": true, "hidden": { "memberPhoneChat": true },
    })
}

fn member_reply(more: bool) -> Value {
    let turn = json!({ "role": "user", "text": "Made-up turn.", "atMs": 1, "cut": false });
    let mut body = json!({ "api": 1, "threadId": "claude-desktop-code:local_x", "more": more, "turns": [turn] });
    if more {
        body["older"] = "cursor".into();
    }
    json!({ "status": 200, "body": body })
}

/// `phone-members.test.mjs` 384
#[test]
fn the_home_asks_the_member_with_tools_only_when_the_member_has_them_else_the_old_query() {
    run(async {
        let engine = start(&short_folder(), json!([member_row()])).await;
        engine.reply_to("fetchMember", member_reply(false));
        let with_tools = format!("{PEER_PATH}&tools=1");
        for (has_tools, query, path) in
            [(true, "?tools=1", &*with_tools), (false, "?tools=1", PEER_PATH), (true, "", PEER_PATH)]
        {
            engine.fakes.turn("tools", has_tools);
            let body = engine.chat(MEMBER, query).await.json();
            assert_eq!(turns(&body), [("user", "Made-up turn.")]);
            assert_eq!(engine.calls(), [json!(["fetchMember", "0123456789abcdef", path])]);
        }
    });
}

/// `phone-members.test.mjs` 436
#[test]
fn the_chat_of_a_member_row_goes_to_a_phone_only_with_the_home_send_text_and_the_member_chat_flag() {
    run(async {
        let phone: Headers<'_> = &[("x-asb-phone-device-id", "phone")];
        let path = format!("/api/threads/{}/chat", encode_component(MEMBER));
        for (sends_text, has_chat) in [(true, true), (false, true), (true, false)] {
            let mut row = member_row();
            if !has_chat {
                row["hidden"]["memberPhoneChat"] = false.into();
            }
            let engine = start(&short_folder(), json!([row])).await;
            engine.fakes.turn("sendText", sends_text);
            engine.reply_to("fetchMember", member_reply(false));
            let answer = engine.get_with(&path, phone).await;
            if sends_text && has_chat {
                assert_eq!(turns(&answer.json()), [("user", "Made-up turn.")]);
                assert_eq!(engine.calls(), [json!(["fetchMember", "0123456789abcdef", PEER_PATH])]);
            } else {
                assert_eq!(answer.error(), no_chat());
                assert_eq!(engine.calls(), NONE);
            }
        }
    });
}

/// `phone-members.test.mjs` 1409
#[test]
fn the_home_exposes_and_forwards_chat_cursors_only_with_member_paging_support() {
    run(async {
        let engine = start(&short_folder(), json!([member_row()])).await;
        engine.reply_to("fetchMember", member_reply(true));
        assert_eq!(engine.chat(MEMBER, "").await.json().get("older"), None);
        assert_eq!(engine.calls(), [json!(["fetchMember", "0123456789abcdef", PEER_PATH])]);
        assert_eq!(engine.chat(MEMBER, "?before=cursor").await.error(), invalid_cursor());
        assert_eq!(engine.calls(), NONE);
        engine.fakes.turn("older", true);
        assert_eq!(engine.chat(MEMBER, "").await.json()["older"], "cursor");
        engine.calls();
        assert_eq!(engine.chat(MEMBER, "?limit=5&before=cursor").await.status, 200);
        let path = format!("{PEER_PATH}&limit=5&before=cursor");
        assert_eq!(engine.calls(), [json!(["fetchMember", "0123456789abcdef", path])]);
        engine.reply_to("fetchMember", json!({ "status": 400, "body": { "error": "Invalid chat cursor." } }));
        assert_eq!(engine.chat(MEMBER, "?before=stale").await.error(), invalid_cursor());
    });
}

/// Not in 1.26.0.
#[test]
fn an_unchanged_chat_of_a_member_gives_a_304_and_an_older_page_and_a_refusal_have_no_tag() {
    run(async {
        let engine = start(&short_folder(), json!([member_row()])).await;
        engine.fakes.turn("older", true);
        engine.reply_to("fetchMember", member_reply(false));
        let chat = async |query: &str, tag: &str| {
            let path = format!("/api/threads/{}/chat{query}", encode_component(MEMBER));
            engine.get_with(&path, &[("if-none-match", tag)]).await
        };
        let first = chat("", "").await;
        let tag = first.header("etag").unwrap();
        let same = chat("", tag).await;
        assert_eq!((same.status, same.header("etag"), &*same.body), (304, Some(tag), ""));
        let older = chat("?before=cursor", tag).await;
        assert_eq!((older.status, older.header("etag")), (200, None));
        engine.reply_to("fetchMember", member_reply(true));
        let changed = chat("", tag).await;
        assert_eq!(changed.status, 200);
        assert!(changed.header("etag").is_some_and(|new_tag| new_tag != tag));
        engine.reply_to("fetchMember", json!({ "status": 500, "body": { "error": "x" } }));
        let failed = chat("", tag).await;
        assert_eq!((failed.status, failed.header("etag")), (503, None));
    });
}

/// `phone-members.test.mjs` 1441
#[test]
fn only_the_board_can_read_and_send_member_chat_with_home_phone_switches_off() {
    run(async {
        let local = json!({ "id": "local", "provider": "claude-desktop-code", "surface": "app" });
        let engine = start(&short_folder(), json!([local, member_row()])).await;
        engine.fakes.turn("sendText", false);
        engine.reply_to("fetchMember", member_reply(false));
        let member = &*encode_component(MEMBER);
        let path = format!("/api/threads/{member}/chat");
        let phone = [("x-asb-phone-device-id", "phone")];
        for header in [("origin", "https://foreign.invalid"), ("host", "foreign.invalid")] {
            assert_eq!(engine.get_with(&path, &[header]).await.status, 403);
        }
        let body = js::stringify(&hello("b"));
        let send = format!("/api/threads/{member}/message");
        assert_eq!(engine.post_with(&send, &body, &[("origin", "https://foreign.invalid")]).await.status, 403);
        assert_eq!(engine.say("local", &hello("b")).await.status, 409);
        assert_eq!(engine.say_as("local", &hello("b"), &device("phone", "Pixel")).await.status, 404);
        assert_eq!(engine.chat("local", "").await.status, 404);
        assert_eq!(engine.say_as(member, &hello("b"), &device("phone", "Pixel")).await.status, 404);
        assert_eq!(engine.get_with(&path, &phone).await.status, 404);
        assert_eq!(engine.calls(), NONE);
        assert_eq!(engine.chat(MEMBER, "").await.status, 200);
        assert_eq!(engine.say(member, &hello("b")).await.status, 200);
        let calls = engine.calls();
        assert_eq!((&calls[0][0], &calls[1][0], calls.len()), (&json!("fetchMember"), &json!("sendPhoneMessage"), 2));
        assert!(str(&calls[1][3]).contains("\"id\":\"loopback\""));
    });
}
