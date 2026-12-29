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

/// `seededRandom` of `test/rollout-writer.mjs`.
struct SeededRandom(u32);

impl SeededRandom {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6D2B_79F5);
        let state = self.0;
        let mut value = (state ^ (state >> 15)).wrapping_mul(1 | state);
        value = value.wrapping_add((value ^ (value >> 7)).wrapping_mul(61 | value)) ^ value;
        f64::from(value ^ (value >> 14)) / 4_294_967_296.0
    }

    fn below(&mut self, count: usize) -> usize {
        (self.next() * count as f64) as usize
    }

    fn pick<'a>(&mut self, items: &'a [String]) -> &'a str {
        let index = self.below(items.len());
        &items[index]
    }
}

/// Random transcripts: all kinds of records that a saved record has, with times that only go forward.
struct Writer {
    random: SeededRandom,
    offset: i64,
    next: u32,
    agents: Vec<String>,
    wrap_ups: Vec<String>,
}

impl Writer {
    fn new(seed: u32) -> Self {
        let offset = -48 * 60 * 60_000;
        Self { random: SeededRandom(seed), offset, next: 0, agents: Vec::new(), wrap_ups: Vec::new() }
    }

    fn step(&mut self) -> i64 {
        self.offset += 1000 + self.random.below(120_000) as i64;
        self.offset
    }

    fn id(&mut self, kind: &str) -> String {
        self.next += 1;
        format!("{kind}_{}", self.next)
    }

    fn event(&mut self) -> Value {
        match self.random.below(12) {
            0 => prompt(self.step()),
            1 => reply(self.step()),
            2 => tool(self.step(), &self.id("tool"), "Bash"),
            3 => failure(self.step()),
            4 => record("system", self.step(), json!({ "subtype": "turn_aborted" })),
            5 => {
                let agent = self.id("agent");
                self.agents.push(agent.clone());
                launch(self.step(), &format!("launch_{}", self.next), &agent)
            }
            6 if self.agents.is_empty() => json!([]),
            6 => {
                let offset = self.step();
                let agent = self.random.pick(&self.agents).to_owned();
                notice(offset, &agent, ["completed", "failed", "killed"][self.random.below(3)])
            }
            7 => message(self.step()),
            8 => {
                let offset = self.step();
                limit(offset, ms(offset + 3_600_000))
            }
            9 => {
                let id = self.id("wrap");
                self.wrap_ups.push(id.clone());
                let offset = self.step();
                let has_ask = self.random.next() < 0.5;
                let input = if has_ask { json!({ "ask": "MARKERQUESTION" }) } else { json!({}) };
                tool_input(offset, &id, "mcp__ccd_turn__wrap_up", input)
            }
            10 if self.wrap_ups.is_empty() => json!([]),
            10 => {
                let offset = self.step();
                result(offset, self.random.pick(&self.wrap_ups), json!({}))
            }
            _ => question(self.step(), &self.id("ask")),
        }
    }

    fn events(&mut self, count: usize) -> Value {
        (0..count).map(|_| self.event()).collect()
    }

    fn part(&mut self) -> Value {
        let count = 5 + self.random.below(50);
        let events = self.events(count);
        let bytes = self.random.below(6000);
        json!([events, filler(self.offset, bytes)])
    }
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

/// The parts of a tail record.
fn parts(record: &Value) -> Vec<&Value> {
    if record["signals"] == "state" { vec![&record["state"]] } else { vec![&record["state"], &record["signals"]] }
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

#[test]
fn claude_lifecycle_positions_from_disk_give_the_result_of_a_full_read_after_appends() {
    let mut writers: Vec<Writer> = (0..40).map(|index| Writer::new(7000 + index)).collect();
    // Some transcripts end in the middle of a line, so the saved offset is before the end of the file.
    let cuts: Vec<String> = writers
        .iter_mut()
        .map(|writer| if writer.random.next() < 0.3 { js::stringify(&reply(writer.step())) } else { String::new() })
        .collect();
    let start = |cut: &str| cut.len().min(30);
    let transcripts: Vec<(String, String)> = writers
        .iter_mut()
        .enumerate()
        .map(|(index, writer)| {
            let text = jsonl(&json!([writer.part(), filler(writer.offset, 16 * 1024), writer.part()]));
            (format!("r{index}"), text + &cuts[index][..start(&cuts[index])])
        })
        .collect();
    let mut fixture = sessions(&transcripts, 4096);
    let records = first_records(&mut fixture);
    for (index, writer) in writers.iter_mut().enumerate() {
        let cut = &cuts[index];
        let rest = if cut.is_empty() { String::new() } else { format!("{}\n", &cut[start(cut)..]) };
        fixture.append(&log(&format!("r{index}")), rest + &jsonl(&writer.part()));
    }
    let (b, b_bytes) = run(&mut fixture, Some(&records));
    let (c, c_bytes) = run(&mut fixture, None);
    assert_eq!(c.len(), 40);
    assert_eq!(b, c);
    assert!(b_bytes * 3 < c_bytes, "B {b_bytes}, C {c_bytes}");
}

/// The baseline also compares a digest of its rows as JSON; the oracle compares each field.
#[test]
fn with_no_positions_the_claude_reader_reads_the_same_bytes_as_before_positions() {
    let mut writers: Vec<Writer> = (0..30).map(|index| Writer::new(8000 + index)).collect();
    let name = |index: usize| format!("r{index}");
    let transcripts: Vec<(String, String)> = writers
        .iter_mut()
        .enumerate()
        .map(|(index, writer)| {
            let events = writer.events(30);
            let filler = filler(writer.offset, 12 * 1024);
            (name(index), jsonl(&json!([events, filler, writer.events(20)])))
        })
        .collect();
    let fixture = sessions(&transcripts, 4096);
    let load = || {
        (0..30).for_each(|index| fixture.set_time(&log(&name(index)), NOW));
        assert_eq!(load(&fixture).len(), 30);
    };
    load();
    for (index, writer) in writers.iter_mut().enumerate() {
        fixture.append_records(&log(&name(index)), &writer.events(15));
    }
    load();
    assert_eq!(fixture.bytes_read(), 939_657);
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

#[cfg(target_os = "linux")]
#[test]
fn a_workflow_run_log_above_8_mb_gets_a_saved_record_with_its_shell_and_a_workflow_stop_time_saves_and_loads() {
    let max_bytes = super::fixture::LIMITS[0];
    let bytes = max_bytes as usize + 1024 * 1024;
    let workflow =
        json!({ "status": "async_launched", "taskId": "wtask0001", "runId": "wf_run1", "taskType": "local_workflow" });
    let records = json!([
        prompt(-600_000),
        tool_input(-590_000, "flow", "Workflow", json!({ "script": "MARKERPROMPT" })),
        result(-589_900, "flow", json!({ "toolUseResult": workflow })),
        reply(-580_000),
        filler(-500_000, bytes),
    ]);
    let mut fixture = sessions(&[("wf", jsonl(&records))], max_bytes);
    let output =
        "Command running in background with ID: kbash001. Output is being written to: /tmp/synthetic/kbash001.output";
    let content = json!([{ "type": "tool_result", "tool_use_id": "call-bash", "content": output }]);
    let shell =
        record("user", -570_000, json!({ "isSidechain": true, "message": { "role": "user", "content": content } }));
    let run_log = "projects/MARKERPROJECT/cli-wf/subagents/workflows/wf_run1/agent-a1.jsonl";
    fixture.write(run_log, jsonl(&json!([shell, filler(-500_000, bytes)])));
    let _peer = live_process(&fixture, "wf");
    let (a, _) = run(&mut fixture, Some(&Records::default()));
    assert_eq!(a[0].background_commands, 1);
    let records = saved(&fixture);
    assert_eq!(records.lifecycles.len(), 2);
    let is_valid = |records: &Records| {
        let section = ClaudeLifecyclePositions(Arc::default());
        records.lifecycles.values().all(|record| section.valid(record))
    };
    assert!(is_valid(&records));
    assert_eq!(records.lifecycles[&fixture.path(run_log)]["lifecycle"]["shells"][0][0], "kbash001");
    // A TaskStop of the workflow: its stop time is saved, and a new engine loads the record and ends the run shell.
    let stopped = json!({
        "message": "Successfully stopped task: wtask0001 (MARKERPROMPT)", "task_id": "wtask0001",
        "task_type": "local_workflow", "command": "MARKERPROMPT",
    });
    let stop = tool_input(-2000, "stop", "TaskStop", json!({ "task_id": "wtask0001" }));
    fixture.append_records(&log("wf"), &json!([stop, result(-1900, "stop", json!({ "toolUseResult": stopped }))]));
    let (b, _) = run(&mut fixture, Some(&records));
    let records = saved(&fixture);
    assert_eq!(b[0].background_commands, 0);
    assert_eq!(b, run(&mut fixture, None).0);
    assert!(is_valid(&records));
    let agents = &records.lifecycles[&fixture.path(&log("wf"))]["lifecycle"]["agents"];
    assert!(
        agents
            .as_array()
            .unwrap()
            .iter()
            .any(|agent| { agent[0] == "wtask0001" && agent[6] == "wf_run1" && agent[7].as_f64() == Some(ms(-1900)) })
    );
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

/// Logs of a usual mix: a few over the tail and most under it.
fn mixed_sessions(max_bytes: u64) -> Fixture {
    let big = |index: i64| {
        let records = json!([
            prompt(-600_000),
            launch(-599_000, &format!("launch{index}"), &format!("kid{index}")),
            message(-598_000),
            reply(-590_000),
            filler(-500_000, max_bytes as usize + 1024 * 1024),
        ]);
        (format!("b{index}"), jsonl(&records))
    };
    let small = |index: i64| {
        let records = json!([prompt(-600_000 + index * 1000), filler(-500_000, 16 * 1024), titles(-400_000)]);
        (format!("s{index}"), jsonl(&records))
    };
    sessions(&(0..2).map(big).chain((0..6).map(small)).collect::<Vec<_>>(), max_bytes)
}

const MIXED_COUNT: u64 = 8;

/// The estimated size of the file with the records of all readers is in 1B.
#[test]
fn claude_near_0_restart_a_new_engine_reads_only_the_guard_bytes_of_each_unchanged_transcript() {
    let mut fixture = mixed_sessions(TAIL_BYTES);
    let records = first_records(&mut fixture);
    assert_eq!(records.tails.len(), MIXED_COUNT as usize);
    let (restarted, bytes) = run(&mut fixture, Some(&records));
    assert_eq!(restarted.len(), MIXED_COUNT as usize);
    assert!(bytes <= MIXED_COUNT * GUARD_BYTES, "{bytes}");
    let (full, full_bytes) = run(&mut fixture, None);
    assert!(full_bytes > 0);
    assert_eq!(restarted, full);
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
fn a_claude_tail_record_with_an_extra_key_a_long_field_a_control_character_or_a_wrong_guard_gives_a_full_read() {
    let (mut fixture, _) = plain_sessions(4);
    let good = first_records(&mut fixture);
    assert_eq!(good.tails.len(), 4);
    let (full, _) = run(&mut fixture, None);
    let target = fixture.path(&log("p0"));
    // Each change, and if the check of the record finds it. The reader finds the others with the file.
    let changes: [(&str, bool, Change); 15] = [
        ("an extra key", true, |record| record["note"] = "MARKERPROMPT".into()),
        ("an extra key in a part", true, |record| record["state"]["extra"] = 1.into()),
        ("a cwd of 1025 characters", true, |record| {
            record["state"]["fields"]["cwd"] = format!("/{}", "a".repeat(1024)).into();
        }),
        ("a title of 1025 characters", true, |record| {
            record["state"]["fields"]["customTitle"] = "a".repeat(1025).into();
        }),
        ("a model of 201 characters", true, |record| record["state"]["fields"]["model"] = "a".repeat(201).into()),
        ("a control character", true, |record| record["state"]["fields"]["cwd"] = "/work/\u{7}synthetic".into()),
        ("a title with a hidden character", true, |record| {
            record["signals"] = record["state"].clone();
            record["signals"]["fields"]["customTitle"] = "a\u{200b}b".into();
        }),
        ("a bad signals string", true, |record| record["signals"] = "other".into()),
        ("a pending tool name with a space", true, |record| {
            record["state"]["pending"] = json!([["call_1", "Bash echo", NOW]]);
        }),
        ("a pending tool ID that is not plain", true, |record| {
            record["state"]["pending"] = json!([["call 1", "Bash", NOW]]);
        }),
        ("wrong guard digest", false, |record| record["guard"] = "0".repeat(32).into()),
        ("another file size", false, |record| {
            record["size"] = js::number(record["size"].as_f64().unwrap() + 1.0);
        }),
        ("another tail limit", false, |record| record["maxBytes"] = 8192.into()),
        ("a lifecycle that is not a row", true, |record| {
            record["state"]["lifecycle"]["messages"] = json!([[SENDER, 1, "MARKERPROMPT"]]);
        }),
        ("a missing pending tool time", true, |record| {
            record["signals"] = record["state"].clone();
            record["signals"]["pending"] = json!([["call_1", "Bash"]]);
        }),
    ];
    let section = ClaudeTailPositions(Arc::default());
    for (name, is_checked, change) in changes {
        let mut records = good.clone();
        let record = records.tails.get_mut(&target).unwrap();
        change(record);
        assert_eq!(section.valid(record), !is_checked, "{name}");
        let (threads, bytes) = run(&mut fixture, Some(&records));
        // This transcript reads its tail of 4 KiB; each other one reads only its guard of 64 bytes.
        assert!(bytes > 4096, "{name}: the log of the bad record is read");
        assert_eq!(threads, full, "{name}");
    }
    // The saved record has the fields that the reader builds, and its parts have the fields of a signal state.
    let keys = |value: &Value| -> Vec<String> {
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort_unstable();
        keys
    };
    let record_keys = [
        "atMs",
        "ctimeMs",
        "dev",
        "guard",
        "guardBytes",
        "ino",
        "k",
        "maxBytes",
        "mtimeMs",
        "offset",
        "signals",
        "size",
        "state",
    ];
    let field_keys = ["agentName", "customTitle", "cwd", "entrypoint", "gitBranch", "model", "sessionId", "version"];
    let lifecycle_keys = [
        "activityAtMs",
        "agentTools",
        "agents",
        "endKind",
        "endedAtMs",
        "eventAtMs",
        "finalAtMs",
        "kind",
        "limitResetsAtMs",
        "messages",
        "promptStartedAtMs",
        "running",
        "shellEnds",
        "shells",
        "startedAtMs",
        "wrapUps",
    ];
    for record in good.tails.values() {
        assert!(section.valid(record));
        assert_eq!(keys(record), record_keys);
        for part in parts(record) {
            assert_eq!(keys(part), ["fields", "lifecycle", "pending", "pendingToolAtMs", "times"]);
            assert_eq!(keys(&part["fields"]), field_keys);
            assert_eq!(keys(&part["lifecycle"]), lifecycle_keys);
            let rows = |rows: &Value, width: usize| {
                assert!(rows.as_array().unwrap().iter().all(|row| row.as_array().unwrap().len() == width), "{rows}");
            };
            rows(&part["lifecycle"]["agents"], 8);
            rows(&part["lifecycle"]["messages"], 2);
            rows(&part["pending"], 3);
        }
    }
}

/// A wrap-up with an ask and reply labels, its result, which ends the turn, and filler.
fn wrap_up_log(bytes: usize) -> String {
    let actions = json!([{ "label": "MARKERREPLYLABEL" }, { "label": "MARKERAPPLABEL", "action": "go" }]);
    let input = json!({ "recap": "MARKERRECAP", "ask": "MARKERWRAPASK which way?", "actions": actions });
    jsonl(&json!([
        prompt(-600_000),
        tool_input(-590_000, "wrap", "mcp__ccd_turn__wrap_up", input),
        result(-589_000, "wrap", json!({})),
        filler(-500_000, bytes),
    ]))
}

const WRAP_UP_MARKERS: [&str; 4] = ["MARKERWRAPASK", "MARKERREPLYLABEL", "MARKERAPPLABEL", "MARKERRECAP"];

#[test]
fn a_wrap_up_ask_and_its_reply_labels_never_go_to_the_positions_file_with_the_question_text_switch_off_and_on() {
    let mut fixture = sessions(&[("wrap", wrap_up_log(64 * 1024))], 64 * 1024);
    let section = ClaudeTailPositions(Arc::default());
    for is_on in [false, true] {
        restart(&mut fixture, Some(&Records::default()));
        fixture.reader.use_question_text(is_on);
        assert_eq!(load(&fixture).len(), 1);
        let records = saved(&fixture);
        let text = file_text(&records);
        assert!(!text.is_empty());
        assert_no_markers(&text, &WRAP_UP_MARKERS);
        assert_no_markers(&text, &[&fixture.path(""), "MARKERPROJECT", "wrap-up:"]);
        assert!(records.tails.values().all(|record| section.valid(record)));
    }
}

#[test]
fn a_pending_wrap_up_keeps_a_tail_record_on_the_switch_off_on_the_switch_on_the_saved_record_is_not_used() {
    // The pending question lasts until the next turn, and one tail read sees the whole log.
    let mut fixture = sessions(&[("wrap", wrap_up_log(8 * 1024))], 64 * 1024);
    let records = first_records(&mut fixture);
    let record = &records.tails[&fixture.path(&log("wrap"))];
    let has_question =
        |part: &&Value| part["pending"].as_array().unwrap().iter().any(|tool| tool[1] == "AskUserQuestion");
    assert!(parts(record).iter().any(has_question), "a tail record for the pending wrap-up");
    assert!(ClaudeTailPositions(Arc::default()).valid(record));
    assert_no_markers(&js::stringify(record), &WRAP_UP_MARKERS);
    // A new engine with the switch off resumes from the record and reads only its guard bytes.
    let (resumed, resumed_bytes) = run(&mut fixture, Some(&records));
    assert!(resumed_bytes <= 128, "{resumed_bytes}");
    // The switch on: the card text needs the full read, so the reader reads the whole transcript, and the rows are the same.
    restart(&mut fixture, Some(&records));
    fixture.reader.use_question_text(true);
    let on = load(&fixture);
    let bytes = fixture.bytes_read();
    assert!(bytes > resumed_bytes * 8 && bytes >= file_size(&fixture, "wrap"), "a whole-transcript read: {bytes}");
    let state =
        |threads: &[Arc<Thread>]| (threads.len(), threads[0].awaiting_user_input, threads[0].pending_tool_count);
    assert_eq!(state(&on), state(&resumed));
    assert_eq!(state(&on), (1, true, 1));
}

#[test]
fn no_question_prompt_message_or_tool_text_goes_to_the_positions_file_with_the_question_text_switch_off_and_on() {
    let one = json!([
        prompt(-600_000),
        titles(-599_000),
        reply(-598_000),
        message(-580_000),
        question(-570_000, "ask"),
        tool(-569_000, "bash", "Bash"),
        result(-568_000, "bash", json!({})),
        filler(-500_000, 64 * 1024),
    ]);
    let two = json!([prompt(-600_000), filler(-500_000, 8 * 1024)]);
    let mut fixture = sessions(&[("one", jsonl(&one)), ("two", jsonl(&two))], 64 * 1024);
    let section = ClaudeTailPositions(Arc::default());
    for is_on in [false, true] {
        restart(&mut fixture, Some(&Records::default()));
        fixture.reader.use_question_text(is_on);
        assert_eq!(load(&fixture).len(), 2);
        let records = saved(&fixture);
        assert_no_markers(&file_text(&records), &TEXT_MARKERS);
        assert_eq!(records.tails.len(), 2);
        assert!(records.tails.values().all(|record| section.valid(record)));
    }
}

/// The store drops the section; the edit of the reader code is about the baseline only.
#[test]
fn a_raised_version_drops_only_its_section() {
    let mut fixture = mixed_sessions(64 * 1024);
    let records = first_records(&mut fixture);
    let (full, _) = run(&mut fixture, None);
    // The rows come from the tail, so a raised tail version reads the rows again.
    let raised_tail = Records { tails: HashMap::new(), ..records.clone() };
    let (threads, bytes) = run(&mut fixture, Some(&raised_tail));
    assert_eq!(threads, full);
    assert!(bytes > MIXED_COUNT * GUARD_BYTES);
    // A raised lifecycle version alone changes no row: the tail record of every transcript is still used.
    let raised_lifecycle = Records { lifecycles: HashMap::new(), ..records };
    let (threads, bytes) = run(&mut fixture, Some(&raised_lifecycle));
    assert_eq!(threads, full);
    assert!(bytes <= MIXED_COUNT * GUARD_BYTES);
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

#[test]
fn a_warm_append_to_a_large_transcript_saves_only_a_canonical_tail_and_the_record_equals_a_fresh_tail() {
    let records = json!([prompt(-600_000), filler(-590_000, 64 * 1024)]);
    let mut fixture = sessions(&[("big", jsonl(&records))], 32 * 1024);
    assert_eq!(first_records(&mut fixture).tails.len(), 1, "the first read is a full tail");
    // A warm append slides the tail window: its result stays in memory and saves no tail record.
    fixture.append_records(&log("big"), &reply(-1000));
    fixture.set_time(&log("big"), ms(1000));
    let warm = load(&fixture);
    let after_append = saved(&fixture);
    assert_eq!(after_append.tails.len(), 0, "a warm append saves no tail record");
    // A new engine reads the tail of the changed log; after that read, its record is the tail of a fresh read.
    let (restarted, _) = run(&mut fixture, Some(&after_append));
    let records = saved(&fixture);
    assert_eq!(restarted, warm);
    assert_eq!(records.tails.len(), 1);
    assert_eq!(run(&mut fixture, Some(&records)).0, restarted);
    let size = records.tails[&fixture.path(&log("big"))]["size"].as_u64();
    assert_eq!(size, Some(file_size(&fixture, "big")));
}

/// The limit of the file in bytes is in 1B.
#[test]
fn the_exact_strings_of_non_ascii_claude_row_fields_load_back() {
    let (folder, title) = ("/work/carpeta-ñandú-项目-🦀", "Título de carpeta-ñandú-项目-🦀");
    let start = json!({ "cwd": folder, "message": { "role": "user", "content": "MARKERPROMPT" } });
    let records = json!([record("user", -1000, start), record("custom-title", 0, json!({ "customTitle": title }))]);
    let mut fixture = sessions(&[("unicode", jsonl(&records))], 64 * 1024);
    let first = first_records(&mut fixture);
    let (_, bytes) = run(&mut fixture, Some(&first));
    assert!(bytes <= GUARD_BYTES, "only the saved guard is read");
    // The record of the restored entry has the strings that the reader took from the first record.
    let restored = &saved(&fixture).tails[&fixture.path(&log("unicode"))];
    assert_eq!(restored["state"]["fields"]["cwd"], folder);
    assert_eq!(restored["state"]["fields"]["customTitle"], title);
}

#[test]
fn e1_newline_ending_claude_logs_save_signals_as_state_partial_lines_save_both_parts_and_two_part_records_still_restore()
 {
    let start = json!([prompt(-600_000), filler(-500_000, 8 * 1024)]);
    // A last line without a newline, so the visible signals differ from the committed state.
    let partial = jsonl(&start) + &js::stringify(&reply(-300_000));
    let mut fixture =
        sessions(&[("complete", jsonl(&json!([start, reply(-400_000)]))), ("partial", partial)], 64 * 1024);
    let mut records = first_records(&mut fixture);
    let (complete, partial) = (fixture.path(&log("complete")), fixture.path(&log("partial")));
    assert_eq!(records.tails[&complete]["signals"], "state");
    assert!(records.tails[&partial]["signals"].is_object());
    let section = ClaudeTailPositions(Arc::default());
    let (full, _) = run(&mut fixture, None);
    // The second time with a record of two full parts, which is the older layout.
    for _ in 0..2 {
        assert!(records.tails.values().all(|record| section.valid(record)));
        let (threads, bytes) = run(&mut fixture, Some(&records));
        assert_eq!(threads, full);
        assert!(bytes <= 2 * GUARD_BYTES, "{bytes}");
        let record = records.tails.get_mut(&complete).unwrap();
        record["signals"] = record["state"].clone();
    }
    // The size of the records of a usual mix against the layout of two parts.
    let mut mixed = mixed_sessions(TAIL_BYTES);
    let mut records = first_records(&mut mixed);
    let compact = file_text(&records).len();
    for record in records.tails.values_mut().filter(|record| record["signals"] == "state") {
        record["signals"] = record["state"].clone();
    }
    let expanded = file_text(&records).len();
    assert!(compact * 10 <= expanded * 7, "expected a drop of 30%: {compact} vs {expanded}");
}

/// The values of a lifecycle with no entries. `extra` replaces some of them.
fn lifecycle(extra: Value) -> Value {
    let base = json!({
        "running": false, "startedAtMs": ms(-600_000), "promptStartedAtMs": ms(-600_000), "activityAtMs": ms(-600_000),
        "eventAtMs": ms(-590_000), "kind": "task_complete", "finalAtMs": ms(-590_000), "endedAtMs": ms(-590_000),
        "endKind": "task_complete", "limitResetsAtMs": 0, "agents": [], "agentTools": [], "wrapUps": [], "shells": [],
        "shellEnds": [], "messages": [],
    });
    with(base, extra)
}

/// Times are whole numbers in the file and floats in the expected values.
fn plain(value: &Value) -> Value {
    js::parse(&js::stringify(value)).unwrap()
}

#[test]
fn e3_claude_record_format_matches_the_expected_encoding_for_the_current_format_versions() {
    let bash = json!({ "command": "MARKERPROMPT", "run_in_background": true });
    let background = json!([
        prompt(-600_000),
        launch(-595_000, "call-agent", "agent-01"),
        tool_input(-590_000, "call-bash", "Bash", bash),
        result(-589_900, "call-bash", json!({ "toolUseResult": { "backgroundTaskId": "bash-01" } })),
        reply(-580_000),
    ]);
    let big = json!([
        prompt(-600_000),
        launch(-595_000, "call-big", "agent-big"),
        reply(-580_000),
        filler(-500_000, 8 * 1024),
    ]);
    let transcripts = [
        ("plain", json!([prompt(-600_000), reply(-590_000), titles(-580_000)])),
        ("question", json!([prompt(-600_000), question(-590_000, "call-ask")])),
        ("bg", background),
        ("msg", json!([prompt(-600_000), reply(-590_000), message(-580_000)])),
        ("big", big),
    ];
    let mut fixture = sessions(&transcripts.map(|(name, records)| (name, jsonl(&records))), 4096);
    let records = first_records(&mut fixture);
    let strip = |records: &HashMap<String, Value>, name: &str| {
        let mut record = records.get(&fixture.path(&log(name)))?.clone();
        let fields = record.as_object_mut().unwrap();
        for key in ["k", "guard", "atMs", "dev", "ino", "mtimeMs", "ctimeMs"] {
            assert!(fields.shift_remove(key).is_some(), "{key}");
        }
        Some(record)
    };
    let agents = |id: &str, tool: &str| {
        let (launched, started, request) = (ms(-594_900), ms(-595_000), ms(-600_000));
        let agent = json!([id, launched, started, request, 0, "", null, 0]);
        json!({ "agents": [agent], "agentTools": [[tool, started, request, 0]] })
    };
    let ended = json!({ "eventAtMs": ms(-580_000), "finalAtMs": ms(-580_000), "endedAtMs": ms(-580_000) });
    let big_lifecycle =
        lifecycle(with(with(agents("agent-big", "call-big"), ended.clone()), json!({ "activityAtMs": ms(-594_900) })));
    let expected = json!({ "size": 9851, "offset": 9851, "guardBytes": 64, "lifecycle": big_lifecycle });
    assert_eq!(strip(&records.lifecycles, "big"), Some(plain(&expected)));
    assert_eq!(records.lifecycles.len(), 1);

    let tail = |size: u64, fields: Value, times: [Option<f64>; 4], lifecycle: &Value, pending: Value| {
        let base = json!({
            "agentName": "", "customTitle": "", "cwd": "", "entrypoint": "", "gitBranch": "MARKERBRANCH", "model": "",
            "sessionId": "", "version": "",
        });
        let [last_final, latest, latest_user, oldest] = times;
        let state = json!({
            "fields": with(base, fields),
            "times": {
                "latestAgentFinalAtMs": last_final, "latestEventAtMs": latest, "latestUserMessageAtMs": latest_user,
                "oldestEventAtMs": oldest,
            },
            "lifecycle": lifecycle,
            "pendingToolAtMs": pending[0][2].as_f64().unwrap_or(0.0),
            "pending": pending,
        });
        let sizes = json!({ "size": size, "offset": size, "guardBytes": 64, "maxBytes": 4096 });
        plain(&with(sizes, json!({ "state": state, "signals": "state" })))
    };
    let at = |offset| Some(ms(offset));
    let titles = json!({ "agentName": "MARKERNAME", "customTitle": "MARKERTITLE" });
    let turn = [at(-590_000), at(-590_000), at(-600_000), at(-600_000)];
    let asked = lifecycle(json!({
        "running": true, "activityAtMs": ms(-590_000), "kind": "task_started", "finalAtMs": 0, "endedAtMs": 0,
        "endKind": "",
    }));
    let shells = json!({ "activityAtMs": ms(-589_900), "shells": [["bash-01", ms(-589_900), 0]] });
    let working = lifecycle(with(with(agents("agent-01", "call-agent"), ended), shells));
    let received = lifecycle(json!({
        "running": true, "startedAtMs": ms(-580_000), "promptStartedAtMs": ms(-580_000),
        "activityAtMs": ms(-580_000), "eventAtMs": ms(-580_000), "kind": "task_started",
        "messages": [[SENDER, ms(-580_000)]],
    }));
    let ask = json!([["call-ask", "AskUserQuestion", ms(-590_000)]]);
    let expected = [
        ("plain", tail(537, titles, turn, &lifecycle(json!({})), json!([]))),
        ("question", tail(360, json!({}), [None, at(-590_000), at(-600_000), at(-600_000)], &asked, ask)),
        ("bg", tail(1239, json!({}), [at(-580_000), at(-580_000), at(-600_000), at(-600_000)], &working, json!([]))),
        ("msg", tail(560, json!({}), [at(-590_000), at(-580_000), at(-600_000), at(-600_000)], &received, json!([]))),
        ("big", tail(9851, json!({}), [None, None, None, at(-500_000)], &big_lifecycle, json!([]))),
    ];
    for (name, expected) in expected {
        assert_eq!(strip(&records.tails, name), Some(expected), "{name}");
    }
}
