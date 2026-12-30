//! `test/reader-positions.test.mjs`: the Claude records. The store (file, key, limits, format of the file) is in 1B and the row states are
//! in 2A, so here a restart gives the records of the last reader to a new one.

use std::collections::HashMap;
use std::fs;
use std::sync::Arc;

use asb_core::claude::desktop::ClaudeReader;
use asb_core::claude::positions::{ClaudeLifecyclePositions, ClaudeTailPositions};
use asb_core::js;
use asb_core::positions_api::PositionSection;
use asb_core::reader::FileScan;
use asb_core::thread::Thread;
use serde_json::{Value, json};

use super::fixture::{Fixture, IDLE, NOW, Saved, WORKING, jsonl, ms, with};

const SENDER: &str = "local_00000000-0000-4000-8000-000000000001";
/// The text of the made-up transcripts that no record may have.
const TEXT_MARKERS: [&str; 7] =
    ["MARKERPROMPT", "MARKERREPLY", "MARKERQUESTION", "MARKEROUTPUT", "MARKERFOLDER", "/", "\\"];
/// The tail limit of the mixed logs. The baseline uses the 8 MiB of the engine; the big logs of many tests at a time make the start of a
/// program slow, and the time limits of the process tests then fail.
const TAIL_BYTES: u64 = 1024 * 1024;
/// The guard of an unchanged transcript.
const GUARD_BYTES: u64 = 64;

// Each record has a git branch, and its text has markers for the privacy tests.
fn record(kind: &str, offset: i64, extra: Value) -> Value {
    super::fixture::event(kind, offset, with(json!({ "gitBranch": "MARKERBRANCH" }), extra))
}

fn prompt(offset: i64) -> Value {
    record("user", offset, json!({ "message": { "role": "user", "content": "MARKERPROMPT" } }))
}

fn reply(offset: i64) -> Value {
    let content = json!([{ "type": "text", "text": "MARKERREPLY" }]);
    record("assistant", offset, json!({ "message": { "stop_reason": "end_turn", "content": content } }))
}

fn tool_input(offset: i64, id: &str, name: &str, input: Value) -> Value {
    let content = json!([{ "type": "tool_use", "id": id, "name": name, "input": input }]);
    record("assistant", offset, json!({ "message": { "content": content } }))
}

fn tool(offset: i64, id: &str, name: &str) -> Value {
    tool_input(offset, id, name, json!({ "command": "MARKERPROMPT" }))
}

fn question(offset: i64, id: &str) -> Value {
    tool_input(offset, id, "AskUserQuestion", json!({ "questions": [{ "question": "MARKERQUESTION?" }] }))
}

fn result(offset: i64, id: &str, extra: Value) -> Value {
    let content = json!([{ "type": "tool_result", "tool_use_id": id, "content": "MARKEROUTPUT" }]);
    record("user", offset, with(json!({ "message": { "content": content } }), extra))
}

fn launch(offset: i64, tool_id: &str, agent_id: &str) -> Value {
    let launched = json!({ "isAsync": true, "status": "async_launched", "agentId": agent_id });
    json!([
        tool_input(offset, tool_id, "Agent", json!({ "prompt": "MARKERPROMPT", "run_in_background": true })),
        result(offset + 100, tool_id, json!({ "toolUseResult": launched })),
    ])
}

fn notice(offset: i64, agent_id: &str, status: &str) -> Value {
    record("user", offset, json!({ "message": { "content": super::fixture::notice_text(agent_id, status) } }))
}

fn message(offset: i64) -> Value {
    let tag = format!("<cross-session-message from-session=\"{SENDER}\">MARKERPROMPT</cross-session-message>");
    let content = format!("MARKERPROMPT\n{tag}");
    record("user", offset, json!({ "isMeta": true, "message": { "content": content } }))
}

fn failure(offset: i64) -> Value {
    record("result", offset, json!({ "is_error": true, "result": "MARKERREPLY" }))
}

fn limit(offset: i64, resets_at_ms: f64) -> Value {
    let content = json!([{ "type": "text", "text": "MARKERREPLY" }]);
    let limits = json!({ "status": "rejected", "resetsAt": js::number(resets_at_ms / 1000.0) });
    let extra = json!({
        "isApiErrorMessage": true, "error": "rate_limit", "quotaLimits": limits,
        "message": { "stop_reason": "stop_sequence", "content": content },
    });
    record("assistant", offset, extra)
}

fn titles(offset: i64) -> Value {
    json!([
        record("custom-title", offset, json!({ "customTitle": "MARKERTITLE" })),
        record("agent-name", offset, json!({ "agentName": "MARKERNAME" })),
    ])
}

/// Records with no lifecycle meaning, so the tail never gives the lifecycle.
fn filler(offset: i64, bytes: usize) -> Value {
    let line = record("progress", offset, json!({ "data": format!("MARKEROUTPUT {}", "x".repeat(1024)) }));
    vec![line; bytes.div_ceil(1100)].into()
}

fn log(name: &str) -> String {
    format!("projects/MARKERPROJECT/cli-{name}.jsonl")
}

/// One session file and one transcript for each name.
fn sessions<T: AsRef<str>>(transcripts: &[(T, String)], max_bytes: u64) -> Fixture {
    let fixture = Fixture { max_bytes, ..Fixture::new() };
    for (index, (name, text)) in transcripts.iter().enumerate() {
        let name = name.as_ref();
        fixture.write(&log(name), text);
        let session = json!({
            "cliSessionId": format!("cli-{name}"), "cwd": fixture.path("MARKERCWD"), "createdAt": ms(-200 * 60_000),
            "lastActivityAt": ms(-60_000 * index as i64),
        });
        fixture.session(name, session);
    }
    fixture
}

/// The saved records of the sections `claude` and `claudeTail`, by the path of their transcript.
#[derive(Clone, Debug, Default, PartialEq)]
struct Records {
    lifecycles: HashMap<String, Value>,
    tails: HashMap<String, Value>,
}

fn section_pair(reader: &Arc<ClaudeReader>) -> [Box<dyn PositionSection>; 2] {
    [Box::new(ClaudeLifecyclePositions(reader.clone())), Box::new(ClaudeTailPositions(reader.clone()))]
}

fn saved(fixture: &Fixture) -> Records {
    let [lifecycles, tails] = section_pair(&fixture.reader).map(|section| Saved::of(&*section).0.into_inner().unwrap());
    Records { lifecycles, tails }
}

/// A new engine in the same folder. `None` is an engine with no positions.
fn restart(fixture: &mut Fixture, records: Option<&Records>) {
    fixture.reader = Arc::default();
    let Some(records) = records else { return };
    for (section, records) in section_pair(&fixture.reader).iter().zip([&records.lifecycles, &records.tails]) {
        section.use_positions(Some(Arc::new(Saved(records.clone().into()))));
    }
}

/// The threads in the order of their IDs.
fn load(fixture: &Fixture) -> Vec<Arc<Thread>> {
    let mut threads = fixture.load_all(NOW).threads;
    threads.sort_by(|a, b| a.id.cmp(&b.id));
    threads
}

/// The threads of a new engine, and the bytes that it read.
fn run(fixture: &mut Fixture, records: Option<&Records>) -> (Vec<Arc<Thread>>, u64) {
    restart(fixture, records);
    let threads = load(fixture);
    (threads, fixture.bytes_read())
}

/// The records after the first load of an engine with an empty positions file.
fn first_records(fixture: &mut Fixture) -> Records {
    run(fixture, Some(&Records::default()));
    saved(fixture)
}

fn thread<'a>(threads: &'a [Arc<Thread>], name: &str) -> &'a Thread {
    threads.iter().find(|thread| thread.external_id == format!("local_{name}")).unwrap()
}

fn file_size(fixture: &Fixture, name: &str) -> u64 {
    fs::metadata(fixture.path(&log(name))).unwrap().len()
}

fn assert_no_markers(text: &str, markers: &[&str]) {
    for marker in markers {
        assert!(!text.contains(marker), "{marker}");
    }
}

/// The records as the text of the file, without the paths, which are not in it.
fn file_text(records: &Records) -> String {
    records.lifecycles.values().chain(records.tails.values()).map(js::stringify).collect()
}

#[test]
fn a_new_engine_with_saved_reader_positions_shows_the_same_rows_as_a_full_read() {
    // Transcripts larger than the tail of 64 KiB, with the lifecycle event before the tail.
    let at = |minutes: i64| -minutes * 60_000;
    let big = 2 * 1024 * 1024;
    let cut = jsonl(&reply(at(3)));
    let messages =
        json!([prompt(at(70)), reply(at(69)), message(at(68)), reply(at(67)), titles(at(67)), filler(at(66), big)]);
    let unfinished = jsonl(&json!([prompt(at(40)), tool(at(39), "work", "Bash"), filler(at(3), big)])) + &cut[..40];
    let agent = json!([prompt(at(60)), launch(at(59), "launch", "kid"), reply(at(58)), filler(at(5), big)]);
    let limited = json!([prompt(at(50)), limit(at(49), ms(3_600_000)), filler(at(48), big)]);
    let transcripts = [
        ("cworking", jsonl(&json!([prompt(at(30)), tool(at(29), "work", "Bash"), filler(at(2), big)]))),
        ("cdone", jsonl(&json!([prompt(at(90)), reply(at(80)), filler(at(70), big)]))),
        ("cfailed", jsonl(&json!([prompt(at(90)), failure(at(85)), filler(at(80), big)]))),
        ("cagent", jsonl(&agent)),
        ("cquestion", jsonl(&json!([prompt(at(20)), filler(at(19), big), question(at(2), "ask")]))),
        ("climited", jsonl(&limited)),
        ("cmessages", jsonl(&messages)),
        ("cunfinished", unfinished),
    ];
    let mut fixture = sessions(&transcripts, 64 * 1024);
    // A running background agent: its own transcript, written one minute ago.
    let child = "projects/MARKERPROJECT/cli-cagent/subagents/agent-kid.jsonl";
    let start =
        record("user", at(4), json!({ "isMeta": true, "isSidechain": true, "message": { "content": "MARKERPROMPT" } }));
    fixture.write(child, jsonl(&json!([start, tool(at(1), "child-work", "Bash")])));
    fixture.set_time(child, ms(at(1)));

    // Before the appends: a working row, a pending question, and a running agent.
    let (a, _) = run(&mut fixture, Some(&Records::default()));
    let records = saved(&fixture);
    assert_eq!(thread(&a, "cworking").lifecycle_running, WORKING);
    assert!(thread(&a, "cquestion").awaiting_user_input);
    assert_eq!(thread(&a, "cagent").lifecycle_running, WORKING);
    let result = result(at(1), "ask", json!({}));
    for (name, text) in [
        ("cworking", jsonl(&reply(at(1)))),
        ("cdone", jsonl(&json!([prompt(at(5)), filler(at(1), 4096)]))),
        ("cagent", jsonl(&json!([notice(at(2), "kid", "completed"), reply(at(1))]))),
        ("cquestion", jsonl(&json!([result, filler(at(1), 2048)]))),
        ("cunfinished", cut[40..].to_owned() + &jsonl(&filler(at(2), 2048))),
    ] {
        fixture.append(&log(name), text);
    }
    let (b, b_bytes) = run(&mut fixture, Some(&records));
    let (c, c_bytes) = run(&mut fixture, None);
    assert_eq!(b, c);
    for (name, running) in [
        ("cworking", IDLE),
        ("cdone", WORKING),
        ("cfailed", IDLE),
        ("cagent", IDLE),
        ("cquestion", WORKING),
        ("climited", IDLE),
        ("cmessages", IDLE),
        ("cunfinished", IDLE),
    ] {
        assert_eq!(thread(&c, name).lifecycle_running, running, "{name}");
    }
    assert_eq!(thread(&c, "climited").limit_resets_at_ms, ms(3_600_000));
    assert_eq!(thread(&c, "cfailed").group_task_end_kind.as_deref(), Some("failed"));
    assert!(!thread(&c, "cquestion").awaiting_user_input);
    // The logs with appends resume at their checkpoint; the logs that did not change use their saved tail result.
    assert!(b_bytes * 10 < c_bytes, "bytes B {b_bytes}, C {c_bytes}");
}

/// Transcripts whose tail has no lifecycle record, so each read scans the full transcript and each transcript gets a record.
fn plain_sessions(count: usize) -> (Fixture, Vec<String>) {
    let records = json!([
        prompt(-600_000),
        launch(-590_000, "launch", "kid"),
        message(-580_000),
        tool(-570_000, "wrap", "mcp__ccd_turn__wrap_up"),
        tool(-560_000, "send", "SendMessage"),
        filler(-500_000, 100 * 1024),
    ]);
    let names: Vec<String> = (0..count).map(|index| format!("p{index}")).collect();
    let transcripts: Vec<(&String, String)> = names.iter().map(|name| (name, jsonl(&records))).collect();
    (sessions(&transcripts, 4096), names)
}

fn append_reply(fixture: &Fixture, name: &str) {
    fixture.append_records(&log(name), &json!([reply(-1000), filler(0, 2048)]));
}

#[test]
fn a_saved_claude_record_that_does_not_agree_with_its_transcript_gives_a_full_read_and_the_same_rows() {
    let (mut fixture, names) = plain_sessions(7);
    let mut records = first_records(&mut fixture);
    assert_eq!(records.lifecycles.len(), 7);
    let paths: Vec<String> = names.iter().map(|name| fixture.path(&log(name))).collect();
    let [truncated, replaced, touched, guarded, other_device, swapped, control] = paths.as_slice() else { panic!() };
    let guard_size = records.lifecycles[guarded]["size"].as_u64().unwrap();
    let touched_ms = records.lifecycles[touched]["mtimeMs"].as_f64().unwrap();
    // All transcripts grow, but the touched one keeps its size.
    for name in names.iter().filter(|name| *name != "p2") {
        append_reply(&fixture, name);
    }
    // Truncation and growth with the same inode.
    let bytes = fs::read(truncated).unwrap();
    fs::write(truncated, &bytes[..1000]).unwrap();
    fixture.append(&log("p0"), &bytes[990..]);
    // A new file with the old name.
    fixture.replace(&log("p1"), fs::read(replaced).unwrap());
    // The same size with a new modification time.
    fixture.set_time(&log("p2"), touched_ms + 5000.0);
    // One changed byte in the guard bytes of a transcript that also grew.
    let mut bytes = fs::read(guarded).unwrap();
    bytes[guard_size as usize - 10] = b'y';
    fs::write(guarded, bytes).unwrap();
    // Another device for one record, and the keys of two records swapped.
    let device = records.lifecycles[other_device]["dev"].as_f64().unwrap();
    records.lifecycles.get_mut(other_device).unwrap()["dev"] = js::number(device + 1.0);
    let control_record = records.lifecycles[control].clone();
    let swapped_record = records.lifecycles.insert(swapped.clone(), control_record.clone()).unwrap();
    records.lifecycles.insert(control.clone(), swapped_record);
    let (b, b_bytes) = run(&mut fixture, Some(&records));
    let (c, _) = run(&mut fixture, None);
    assert_eq!(b, c);
    let sizes: u64 = names.iter().map(|name| file_size(&fixture, name)).sum();
    assert!(b_bytes >= sizes, "B {b_bytes}, sizes {sizes}");
    // The control transcript with its own record resumes and reads only its tail and new bytes.
    records.lifecycles = HashMap::from([(control.clone(), control_record)]);
    append_reply(&fixture, "p6");
    let (resumed, resumed_bytes) = run(&mut fixture, Some(&records));
    let (full, full_bytes) = run(&mut fixture, None);
    assert_eq!(resumed, full);
    let least = file_size(&fixture, "p6") - 32 * 1024;
    assert!(full_bytes - resumed_bytes > least, "resumed {resumed_bytes}, full {full_bytes}");
}

/// A live process of the session `name` that started before its shells, so their count shows.
#[cfg(target_os = "linux")]
fn live_process(fixture: &Fixture, name: &str) -> super::fixture::Peer {
    let peer = super::fixture::Peer::new();
    let record = json!({
        "sessionId": format!("cli-{name}"), "hostSessionId": format!("local_{name}"),
        "statusUpdatedAt": ms(-60_000), "startedAt": ms(-700_000),
    });
    peer.write(fixture, record);
    peer
}

#[cfg(target_os = "linux")]
#[test]
fn a_saved_record_with_an_open_background_shell_resumes_and_the_appended_end_removes_the_count() {
    let command = json!({ "command": "MARKERPROMPT", "run_in_background": true });
    let records = json!([
        prompt(-600_000),
        tool_input(-590_000, "call-bash", "Bash", command),
        result(-589_900, "call-bash", json!({ "toolUseResult": { "backgroundTaskId": "bash0001" } })),
        reply(-580_000),
        filler(-500_000, 100 * 1024),
    ]);
    let mut fixture = sessions(&[("bg", jsonl(&records))], 4096);
    let _peer = live_process(&fixture, "bg");
    let (a, _) = run(&mut fixture, Some(&Records::default()));
    assert_eq!(a[0].background_commands, 1);
    let records = saved(&fixture);
    assert_eq!(records.lifecycles[&fixture.path(&log("bg"))]["lifecycle"]["shells"][0][0], "bash0001");
    fixture.append_records(&log("bg"), &notice(-1000, "bash0001", "completed"));
    let (b, b_bytes) = run(&mut fixture, Some(&records));
    assert!(b_bytes < 32 * 1024, "B {b_bytes}");
    assert_eq!(b[0].background_commands, 0);
    assert_eq!(b, run(&mut fixture, None).0);
}

type Change = fn(&mut Value);

#[test]
fn a_bad_claude_section_or_record_drops_only_its_own_records() {
    let (mut fixture, names) = plain_sessions(3);
    let good = first_records(&mut fixture);
    assert_eq!(good.lifecycles.len(), 3);
    names.iter().for_each(|name| append_reply(&fixture, name));
    let (full, _) = run(&mut fixture, None);
    // The store gives no record of a section that is missing or has another format version.
    let no_section = Records { lifecycles: HashMap::new(), ..good.clone() };
    assert_eq!(run(&mut fixture, Some(&no_section)).0, full);
    let changes: [(&str, Change); 14] = [
        ("bad kind", |record| record["lifecycle"]["kind"] = "MARKERREPLY".into()),
        ("bad agent kind", |record| record["lifecycle"]["agents"][0][5] = "working".into()),
        ("negative offset", |record| record["offset"] = (-1).into()),
        ("offset after size", |record| record["offset"] = js::number(record["size"].as_f64().unwrap() + 1.0)),
        ("other guard size", |record| record["guardBytes"] = 63.into()),
        ("agent ID with a space", |record| record["lifecycle"]["agents"][0][0] = "kid one".into()),
        ("tool ID with a slash", |record| record["lifecycle"]["agentTools"][0][0] = "launch/MARKERFOLDER".into()),
        ("two agents with one ID", |record| {
            let agents = record["lifecycle"]["agents"].as_array_mut().unwrap();
            agents.push(agents[0].clone());
        }),
        ("short agent row", |record| drop(record["lifecycle"]["agents"][0].as_array_mut().unwrap().pop())),
        ("workflow not 0 or 1", |record| record["lifecycle"]["agentTools"][0][3] = true.into()),
        ("message sender with text", |record| record["lifecycle"]["messages"][0][0] = "MARKERPROMPT text".into()),
        ("21 messages", |record| {
            let messages = (0..21).map(|index| json!([format!("local_{index}"), index])).collect();
            record["lifecycle"]["messages"] = messages;
        }),
        ("text field", |record| record["note"] = "MARKERPROMPT".into()),
        ("text in the lifecycle", |record| record["lifecycle"]["latestUserMessage"] = "MARKERPROMPT".into()),
    ];
    let section = ClaudeLifecyclePositions(Arc::default());
    for (name, change) in changes {
        let mut records = good.clone();
        let record = records.lifecycles.get_mut(&fixture.path(&log("p1"))).unwrap();
        assert!(section.valid(record), "{name}");
        change(record);
        assert!(!section.valid(record), "{name}");
        assert_eq!(run(&mut fixture, Some(&records)).0, full, "{name}");
    }
}

#[test]
fn the_claude_lifecycle_records_have_no_message_text_path_or_raw_guard_bytes_the_tail_records_hold_only_the_row_fields()
{
    let transcript = |tool_id: &str| {
        jsonl(&json!([
            prompt(-600_000),
            titles(-599_000),
            reply(-598_000),
            prompt(-590_000),
            launch(-589_000, tool_id, "kid"),
            message(-580_000),
            tool_input(-570_000, "wrap", "mcp__ccd_turn__wrap_up", json!({ "ask": "MARKERQUESTION" })),
            result(-569_000, "wrap", json!({})),
            question(-560_000, "ask"),
            filler(-500_000, 16 * 1024),
        ]))
    };
    // A tool ID with a space or a slash is not a plain ID: the store drops the record of that transcript.
    let transcripts = [
        ("ok", transcript("launch")),
        ("space", transcript("launch one")),
        ("slash", transcript("launch/MARKERFOLDER")),
    ];
    let mut fixture = sessions(&transcripts, 4096);
    let mut records = first_records(&mut fixture);
    let [lifecycle_section, tail_section] = section_pair(&fixture.reader);
    records.lifecycles.retain(|_, record| lifecycle_section.valid(record));
    records.tails.retain(|_, record| tail_section.valid(record));
    let ok = fixture.path(&log("ok"));
    assert_eq!(records.lifecycles.keys().collect::<Vec<_>>(), [&ok]);
    let text = file_text(&records);
    assert_no_markers(&text, &TEXT_MARKERS);
    let transcript = fs::read(&ok).unwrap();
    let guard = &transcript[transcript.len() - GUARD_BYTES as usize..];
    let hex: String = guard.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_no_markers(&text, &[str::from_utf8(guard).unwrap(), &hex]);
    let lifecycle = &records.lifecycles[&ok]["lifecycle"];
    let count = |key: &str| lifecycle[key].as_array().unwrap().len();
    assert_eq!(["agents", "agentTools", "wrapUps", "messages"].map(count), [1, 1, 1, 1]);
    let mut strings = Vec::new();
    collect_strings(&records.lifecycles[&ok], &mut strings);
    let allowed = ["", "x", "task_started", "task_complete", "failed", "cancelled", "kid", "launch", "wrap", SENDER];
    for text in strings {
        let is_digest = text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
        assert!(is_digest || allowed.contains(&text), "{text}");
    }
}

fn collect_strings<'a>(value: &'a Value, strings: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => strings.push(text),
        Value::Array(items) => items.iter().for_each(|item| collect_strings(item, strings)),
        Value::Object(fields) => fields.values().for_each(|field| collect_strings(field, strings)),
        _ => {}
    }
}

/// The bytes that a new engine with these records reads for the transcript of one session alone.
fn bytes_of(fixture: &mut Fixture, records: Option<&Records>, name: &str) -> u64 {
    restart(fixture, records);
    let scan = FileScan::untrusted();
    let scope = &fixture.source.cache_scope;
    let index = fixture.reader.project_index(&fixture.source.projects_dir, &scan, scope);
    let entry = fixture.reader.current_root(&index, &format!("cli-{name}"), &scan, scope).unwrap();
    let options = asb_core::claude::transcript::ReadOptions {
        max_bytes: fixture.max_bytes,
        cache_scope: scope,
        scan: &scan,
        now_ms: NOW,
        live_started_at_ms: None,
    };
    fixture.reader.read_root_signals(&entry, &index, &options);
    fixture.bytes_read()
}

#[test]
fn claude_tail_differential_append_truncate_and_same_size_replacement_match_a_full_read_under_both_file_formats() {
    let small = jsonl(&json!([prompt(-600_000), filler(-500_000, 8 * 1024), titles(-490_000)]));
    let big = jsonl(&json!([prompt(-600_000), filler(-500_000, TAIL_BYTES as usize + 1024)]));
    let transcripts = [
        ("grown", small.clone()),
        ("shrunk", small.clone()),
        ("replaced", small.clone()),
        ("untouched", small),
        ("big", big.clone()),
        ("bigGrown", big),
    ];
    let mut fixture = sessions(&transcripts, TAIL_BYTES);
    let records = first_records(&mut fixture);
    assert_eq!(records.tails.len(), transcripts.len());
    fixture.append_records(&log("grown"), &reply(-1000));
    fixture.append_records(&log("bigGrown"), &reply(-1000));
    fs::File::options().write(true).open(fixture.path(&log("shrunk"))).unwrap().set_len(4000).unwrap();
    let replacement = transcripts[2].1.replace("MARKERTITLE", "REPLACEMENT");
    assert_eq!(replacement.len(), transcripts[2].1.len());
    fixture.replace(&log("replaced"), replacement);
    let (full, full_bytes) = run(&mut fixture, None);
    assert_eq!(run(&mut fixture, Some(&records)).0, full);
    for name in ["grown", "shrunk", "replaced"] {
        let bytes = bytes_of(&mut fixture, Some(&records), name);
        assert!(bytes > GUARD_BYTES, "a changed small log reads its tail: {name} {bytes}");
    }
    for name in ["untouched", "big"] {
        let bytes = bytes_of(&mut fixture, Some(&records), name);
        assert!(bytes <= GUARD_BYTES, "an unchanged log reads only its guard: {name} {bytes}");
    }
    let resumed = bytes_of(&mut fixture, Some(&records), "bigGrown");
    let whole = bytes_of(&mut fixture, None, "bigGrown");
    assert!(resumed > TAIL_BYTES && resumed < whole, "the large append resumes its lifecycle: {resumed}");
    // The first file format has the lifecycle records, but its version is not used, so the store gives none of them.
    assert_eq!(run(&mut fixture, Some(&Records::default())), (full, full_bytes));
}

#[test]
fn a_restored_claude_entry_with_a_pending_question_is_evicted_when_the_question_text_switch_turns_on() {
    let records = json!([prompt(-600_000), filler(-590_000, 8 * 1024), question(-500_000, "ask")]);
    let mut fixture = sessions(&[("q", jsonl(&records))], 64 * 1024);
    let records = first_records(&mut fixture);
    restart(&mut fixture, Some(&records));
    let question = |fixture: &Fixture| load(fixture)[0].pending_tools[0].question.clone();
    assert_eq!(question(&fixture), None);
    assert!(fixture.bytes_read() <= GUARD_BYTES);
    // The gateway turns the switch on after the first scan: the restored entry is evicted, so the next read keeps the text.
    fixture.reader.use_question_text(true);
    assert_eq!(question(&fixture).as_deref(), Some("MARKERQUESTION?"));
}
