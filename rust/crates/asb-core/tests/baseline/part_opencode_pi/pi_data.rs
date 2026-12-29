//! `test/pi-data.test.mjs`, up to the threads. In later parts: the rows of `buildSwitchboardDashboard` (2A), the tracker and the sounds of
//! "state: ..." and "a turn that ends under a live record ..." (2B), `openSwitchboardThread` of the two focus tests (2D), and the server of
//! "a live Pi row with no focus target ..." (2E). "the Bridge state folder of the Pi sidecar ..." is in `platform_paths`.

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use asb_core::js::{date_parse, to_iso_string};
use asb_core::path::{join, resolve};
use asb_core::pi::{
    PI_WT_FOCUS_ERROR, PiReader, PiRecord, focus_pi_in_windows_terminal, pi_records_dir, pi_sessions_dir,
};
use asb_core::platform::{Env, Platform};
use asb_core::reader::{FileScan, Loaded, ProviderState, ProviderStatus, ReaderSource, SourceReader};
use asb_core::thread::{Thread, ThreadStatus};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{set_file_time, thread, write_file};
use crate::support::{at, env};

const ID: &str = "0f1e2d3c-4b5a-4697-8877-665544332211";
const CLOSED: (&str, &str) = ("idle", "The last task ended.");
const NOT_LIVE: (&str, &str) = ("unknown", "No live Pi process is known for this session.");

fn now() -> i64 {
    date_parse("2026-12-17T12:00:00Z").unwrap()
}

/// The time of a minute after 11:00.
fn minute_ms(minute: i64) -> f64 {
    (now() - 60 * 60_000 + minute * 60_000) as f64
}

fn header(id: &str) -> Value {
    json!({ "type": "session", "version": 3, "id": id, "timestamp": to_iso_string(minute_ms(0)).unwrap(), "cwd": "/work/demo" })
}

fn message(minute: i64, message: Value) -> Value {
    json!({ "type": "message", "id": format!("a{minute}"), "parentId": null, "timestamp": to_iso_string(minute_ms(minute)).unwrap(),
        "message": message })
}

fn user(minute: i64) -> Value {
    message(minute, json!({ "role": "user", "content": "secret prompt text" }))
}

fn assistant(minute: i64, stop_reason: &str) -> Value {
    message(
        minute,
        json!({ "role": "assistant", "content": [{ "type": "text", "text": "Done." }], "stopReason": stop_reason,
        "provider": "synthetic", "model": "model-1", "usage": {} }),
    )
}

fn info(name: &str) -> Value {
    json!({ "type": "session_info", "name": name })
}

fn jsonl(entries: &[Value]) -> String {
    entries.iter().map(|entry| format!("{entry}\n")).collect()
}

/// A home with the sessions folder, the records folder, and a `/proc` with Pi 4242 (start 777) in the kitty 300.
struct Home {
    folder: TempDir,
    data_dir: String,
    records_dir: String,
}

impl Home {
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        for (pid, comm, parent) in [(4242, "pi", 300), (300, "kitty", 1)] {
            write_file(at(&folder, &format!("proc/{pid}/stat")), format!("{pid} ({comm}) S {parent}\n"));
        }
        fs::create_dir(at(&folder, "sessions")).unwrap();
        fs::create_dir(at(&folder, "records")).unwrap();
        Self { data_dir: at(&folder, "sessions"), records_dir: at(&folder, "records"), folder }
    }

    /// A session file of one minute ago.
    fn session(&self, name: &str, text: &str) -> String {
        let file = join(&[&self.data_dir, "--work-demo--", name]);
        write_file(&file, text);
        set_file_time(&file, (now() - 60_000) as f64);
        file
    }

    /// The record of a session, with these other members; `null` takes a member away.
    fn put(&self, id: &str, fields: &Value) {
        let mut record = json!({ "sessionId": id, "sessionFile": "/x.jsonl", "cwd": "/work/demo", "state": "idle", "lastOutcome": "",
            "stateAtMs": now() - 30_000, "piPid": 4242, "piStartTicks": "777", "kittyWindowId": "7", "kittyListenOn": "unix:@kitty-300",
            "receiver": true });
        record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        record.as_object_mut().unwrap().retain(|_, value| !value.is_null());
        fs::write(join(&[&self.records_dir, &format!("{id}.json")]), record.to_string()).unwrap();
    }

    fn reader(&self, platform: Platform) -> PiReader {
        let mut reader = PiReader::new(&Env::new(), "/nowhere", platform);
        reader.records_dir.clone_from(&self.records_dir);
        reader.proc_dir = at(&self.folder, "proc");
        reader.start_of = Box::new(start_of);
        reader.find_executable = Box::new(|_| Ok(None));
        reader
    }

    fn load(&self, reader: &PiReader) -> Loaded {
        reader.load_sessions(&self.data_dir, now(), 500).unwrap()
    }
}

fn start_of(pid: u32) -> Option<String> {
    (pid == 4242).then(|| "777".to_owned())
}

fn status(thread: &Thread) -> (&str, &str) {
    let ThreadStatus { state, reason } = thread.pi_status.as_ref().unwrap();
    (state, reason)
}

fn absolute(path: &str) -> String {
    resolve(&asb_core::path::current_dir().unwrap(), &[path])
}

#[test]
fn the_sessions_folder_follows_pi_coding_agent_session_dir_then_pi_coding_agent_dir_then_pi_agent() {
    let home = absolute("/home/someone");
    let sessions_dir = |values: &[(&str, &str)]| pi_sessions_dir(&env(values), &home).unwrap();
    assert_eq!(sessions_dir(&[]), join(&[&home, ".pi", "agent", "sessions"]));
    assert_eq!(sessions_dir(&[("PI_CODING_AGENT_DIR", "~/agent")]), join(&[&home, "agent", "sessions"]));
    let both = [("PI_CODING_AGENT_DIR", "/x"), ("PI_CODING_AGENT_SESSION_DIR", " ~/s ")];
    assert_eq!(sessions_dir(&both), join(&[&home, "s"]));
    // A relative value is resolved from the working folder.
    assert_eq!(sessions_dir(&[("PI_CODING_AGENT_SESSION_DIR", "rel")]), absolute("rel"));
}

#[test]
fn a_missing_folder_is_not_installed_and_has_no_rows() {
    let home = Home::new();
    let loaded = home.reader(Platform::CURRENT).load_sessions(&at(&home.folder, "none"), now(), 500).unwrap();
    assert_eq!((loaded.provider.installed, loaded.provider.status), (false, ProviderStatus::Missing));
    assert_eq!(loaded.threads, []);
}

#[test]
fn rows_header_rules_fields_title_rule_7_day_window_and_a_custom_folder_with_files_directly_in_it() {
    const CLEARED: &str = "11111111-0000-4000-8000-000000000000";
    const DIRECT: &str = "44444444-0000-4000-8000-000000000000";
    let home = Home::new();
    let model_change = json!({ "type": "model_change" });
    let one = [
        header(ID),
        info("  Fix the parser  "),
        user(1),
        model_change,
        info("   "),
        info("Final title"),
        assistant(2, "stop"),
    ];
    let file = home.session("one.jsonl", &jsonl(&one));
    home.session("cleared.jsonl", &jsonl(&[header(CLEARED), info("Old"), info(""), user(3)]));
    let old = home.session("old.jsonl", &jsonl(&[header("22222222-0000-4000-8000-000000000000")]));
    set_file_time(old, (now() - 8 * 86_400_000) as f64);
    let mut no_cwd = header("33333333-0000-4000-8000-000000000000");
    no_cwd["cwd"] = json!("relative");
    home.session("nocwd.jsonl", &jsonl(&[no_cwd]));
    home.session("noheader.jsonl", &jsonl(&[user(1)]));
    let mut bad_id = header(ID);
    bad_id["id"] = json!(7);
    home.session("badid.jsonl", &jsonl(&[bad_id]));
    let direct = join(&[&home.data_dir, "direct.jsonl"]);
    write_file(&direct, jsonl(&[header(DIRECT)]));
    set_file_time(&direct, (now() - 1000) as f64);

    let reader = home.reader(Platform::CURRENT);
    let loaded = home.load(&reader);
    let ids: Vec<&str> = loaded.threads.iter().map(|thread| &*thread.external_id).collect();
    // The newest file first; the two others have one time and the order of the listing.
    assert_eq!(ids, [DIRECT, CLEARED, ID]);
    let wanted = Thread {
        id: format!("pi:{ID}"),
        external_id: ID.into(),
        provider: "pi".into(),
        provider_label: "Pi".into(),
        source: "pi".into(),
        surface: "cli".into(),
        title: "Final title".into(),
        cwd: "/work/demo".into(),
        project_name: "demo".into(),
        model: "synthetic/model-1".into(),
        created_at_ms: minute_ms(0),
        updated_at_ms: minute_ms(2),
        transcript_activity_at_ms: minute_ms(2),
        pi_status: Some(ThreadStatus { state: "idle", reason: "The last task ended.".into() }),
        pi_session_file: Some(file),
        ..Thread::default()
    };
    assert_eq!(*thread(&loaded, ID), wanted);
    assert_eq!(thread(&loaded, CLEARED).title, "Pi session 11111111");
    assert_eq!(thread(&loaded, DIRECT).updated_at_ms, (now() - 1000) as f64);
    assert!(!format!("{loaded:?}").contains("secret prompt"));
    assert_eq!(loaded.provider, ProviderState { thread_count: Some(3), ..ProviderState::default() });
    assert_eq!(reader.load_sessions(&home.data_dir, now(), 1).unwrap().threads.len(), 1);
}

#[test]
fn state_a_closed_turn_is_idle_an_open_turn_is_unknown_never_working() {
    let home = Home::new();
    let tool_result = message(
        2,
        json!({ "role": "toolResult", "toolCallId": "t", "toolName": "bash", "content": [], "isError": true }),
    );
    let cases = [
        ("stop", vec![assistant(2, "stop")], CLOSED),
        ("length", vec![assistant(2, "length")], CLOSED),
        ("error", vec![assistant(2, "error")], CLOSED),
        ("aborted", vec![assistant(2, "aborted")], CLOSED),
        ("user", vec![assistant(1, "stop"), user(2)], NOT_LIVE),
        ("tooluse", vec![assistant(2, "toolUse")], NOT_LIVE),
        ("toolresult", vec![tool_result], NOT_LIVE),
        ("broken", vec![assistant(2, "stop")], CLOSED),
    ];
    for (name, entries, _) in &cases {
        let mut text = jsonl(&[&[header(name), user(0)], &entries[..]].concat());
        if *name == "broken" {
            text.push_str(r#"{"type":"message","mess"#);
        }
        home.session(&format!("{name}.jsonl"), &text);
    }
    let reader = home.reader(Platform::CURRENT);
    let loaded = home.load(&reader);
    assert_eq!(loaded.threads.len(), cases.len());
    for (name, _, wanted) in cases {
        let thread = thread(&loaded, name);
        assert_eq!(status(thread), wanted, "{name}");
        assert_eq!(
            (thread.live, thread.lifecycle_running, &*thread.latest_lifecycle_kind),
            (false, None, ""),
            "{name}"
        );
    }
    // The open turn of user.jsonl ends: the same row closes with no signal of a task end.
    home.session("user.jsonl", &jsonl(&[header("user"), user(0), assistant(5, "stop")]));
    let after = home.load(&reader);
    let closed = thread(&after, "user");
    assert_eq!((status(closed), closed.latest_task_ended_at_ms), (CLOSED, 0.0));
}

#[test]
fn an_unchanged_file_is_not_read_again_and_a_changed_size_or_mtime_is() {
    let home = Home::new();
    let reader = home.reader(Platform::CURRENT);
    let title = || home.load(&reader).threads[0].title.clone();
    let file = home.session("cache.jsonl", &jsonl(&[header(ID), info("First")]));
    assert_eq!(title(), "First");
    // Same size and mtime: the cached row stays although the bytes differ.
    home.session("cache.jsonl", &jsonl(&[header(ID), info("Other")]));
    assert_eq!(title(), "First");
    let mut appended = OpenOptions::new().append(true).open(&file).unwrap();
    appended.write_all(jsonl(&[info("Second")]).as_bytes()).unwrap();
    drop(appended);
    set_file_time(&file, (now() - 60_000) as f64);
    assert_eq!(title(), "Second");
    // The same size with another time.
    home.session("cache.jsonl", &jsonl(&[header(ID), info("First"), info("Fourth")]));
    set_file_time(&file, (now() - 59_000) as f64);
    assert_eq!(title(), "Fourth");
}

#[test]
fn the_records_folder_is_the_pi_folder_of_the_asb_state_folder() {
    let home = absolute("/home/someone");
    let records_dir = |values: &[(&str, &str)]| pi_records_dir(&env(values), &home, Platform::Linux);
    assert_eq!(records_dir(&[]), join(&[&home, ".local", "state", "asb", "pi"]));
    assert_eq!(records_dir(&[("XDG_STATE_HOME", "/state")]), join(&["/state", "asb", "pi"]));
}

#[test]
fn a_record_with_a_windows_terminal_value_that_is_not_a_guid_session_or_an_asb_pi_window_name_is_invalid() {
    let is_valid = |fields: &Value| {
        let mut record = json!({ "sessionId": ID, "state": "idle", "lastOutcome": "", "stateAtMs": 1, "piPid": 4242, "piStartTicks": "777" });
        record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        PiRecord::parse(&record, ID).is_some()
    };
    for fields in [
        json!({}),
        json!({ "wtSession": "0f1E2d3C-4b5A-6978-8a9b-0c1d2e3f4a5b" }),
        json!({ "wtWindow": "asb-pi-1" }),
        json!({ "wtWindow": "asb-pi-Ab_-1234" }),
    ] {
        assert!(is_valid(&fields), "{fields}");
    }
    for fields in [
        json!({ "wtSession": "" }),
        json!({ "wtSession": "0f1e2d3c4b5a69788a9b0c1d2e3f4a5b" }),
        json!({ "wtSession": "{0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b}" }),
        json!({ "wtSession": 7 }),
        json!({ "wtWindow": "asb-pi-" }),
        json!({ "wtWindow": "asb-pi-123456789" }),
        json!({ "wtWindow": "asb-pi-a b" }),
        json!({ "wtWindow": "other-1" }),
        json!({ "wtWindow": null }),
    ] {
        assert!(!is_valid(&fields), "{fields}");
    }
}

#[test]
fn live_records_working_done_failed_and_idle_a_stale_bad_or_oversized_record_keeps_the_file_rules_and_is_not_deleted() {
    let home = Home::new();
    for id in ["working", "done", "failed", "idle", "stale", "bad", "big", "wrongid"] {
        home.session(&format!("{id}.jsonl"), &jsonl(&[header(id), user(0)]));
    }
    home.put("working", &json!({ "state": "working" }));
    home.put("done", &json!({ "lastOutcome": "done" }));
    home.put("failed", &json!({ "lastOutcome": "failed" }));
    home.put("idle", &json!({ "kittyWindowId": null }));
    home.put("stale", &json!({ "state": "working", "piStartTicks": "778" }));
    fs::write(join(&[&home.records_dir, "bad.json"]), r#"{"sessionId":"#).unwrap();
    home.put("big", &json!({ "state": "working", "pad": "x".repeat(17 * 1024) }));
    home.put("wrongid", &json!({ "sessionId": "working", "state": "working" }));
    let loaded = home.load(&home.reader(Platform::CURRENT));
    // kitty focus is Linux only.
    let linux = !cfg!(windows);
    let at_ms = (now() - 30_000) as f64;
    for (id, state, lifecycle_running, kind, can_focus) in [
        ("working", ("working", "The Pi session works on a task."), true, "", linux),
        ("done", CLOSED, false, "task_complete", linux),
        ("failed", ("idle", "The last task failed."), false, "failed", linux),
        // No kitty window ID: live, but no focus.
        ("idle", CLOSED, false, "", false),
    ] {
        let thread = thread(&loaded, id);
        assert_eq!((status(thread), thread.live, thread.can_focus), (state, true, can_focus), "{id}");
        assert_eq!((thread.lifecycle_running, &*thread.latest_lifecycle_kind), (Some(lifecycle_running), kind), "{id}");
        assert_eq!((thread.updated_at_ms, thread.cli_process_check_at_ms), (at_ms, (now() + 30_000) as f64), "{id}");
    }
    for id in ["stale", "bad", "big", "wrongid"] {
        let thread = thread(&loaded, id);
        assert_eq!((status(thread), thread.live, thread.can_focus), (NOT_LIVE, false, false), "{id}");
    }
    // Stale and bad records stay on disk.
    for id in ["stale", "bad", "big"] {
        assert!(fs::exists(join(&[&home.records_dir, &format!("{id}.json")])).unwrap(), "{id}");
    }
    let windows = home.load(&home.reader(Platform::Windows));
    let working = thread(&windows, "working");
    assert_eq!((status(working).0, working.can_focus), ("working", false));
}

#[cfg(unix)]
#[test]
fn open_focuses_the_kitty_window_of_a_live_record_checks_it_again_and_fails_with_one_error_otherwise() {
    use asb_core::focus::KittyFocus;
    use asb_core::pi::{PI_FOCUS_ERROR, focus_pi_in_kitty};

    let home = Home::new();
    home.session("live.jsonl", &jsonl(&[header(ID)]));
    home.put(ID, &json!({ "state": "working" }));
    assert!(home.load(&home.reader(Platform::Linux)).threads[0].can_focus);
    let calls: RefCell<Vec<String>> = RefCell::default();
    let proc_dir = at(&home.folder, "proc");
    let no_start = |_: u32| Some("1".to_owned());
    let focus = |id: &str, start_of: &dyn Fn(u32) -> Option<String>, broken: &str| {
        let exec = |args: &[&str]| {
            calls.borrow_mut().push(args.join(" "));
            let list = r#"[{"id":1,"tabs":[{"windows":[{"id":7,"title":"pi"}]}],"wm_class":"kitty"}]"#;
            if args[3] == broken { Err("no kitty") } else { Ok(if args[3] == "ls" { list } else { "" }.to_owned()) }
        };
        focus_pi_in_kitty(&home.records_dir, id, &proc_dir, start_of, exec)
    };
    let focused = focus(ID, &start_of, "").unwrap();
    assert_eq!(focused.kitty_pid, Some(300));
    let wanted = ["@ --to unix:@kitty-300 focus-window --match id:7", "@ --to unix:@kitty-300 ls"];
    assert_eq!(calls.take(), wanted);
    // A failed title read is no error.
    assert_eq!(focus(ID, &start_of, "ls"), Ok(KittyFocus { kitty_pid: Some(300), title: None }));
    assert_eq!(calls.take(), wanted);
    // The record goes stale before the click: one error, no kitty call.
    for (id, start_of) in
        [(ID, &no_start as &dyn Fn(u32) -> _), ("../x", &start_of), ("../records/x", &start_of), ("none", &start_of)]
    {
        assert_eq!(focus(id, start_of, "").unwrap_err().0, PI_FOCUS_ERROR, "{id}");
    }
    assert!(calls.take().is_empty());
    assert_eq!(focus(ID, &start_of, "focus-window").unwrap_err().0, PI_FOCUS_ERROR);
}

#[test]
fn windows_a_record_with_an_asb_window_name_focuses_that_windows_terminal_window_checks_it_again_and_fails_with_one_error_otherwise()
 {
    const USER: &str = "11111111-0000-4000-8000-000000000000";
    let home = Home::new();
    home.session("live.jsonl", &jsonl(&[header(ID)]));
    home.session("user.jsonl", &jsonl(&[header(USER)]));
    let mut fields =
        json!({ "kittyWindowId": null, "kittyListenOn": null, "wtSession": "0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b" });
    // A Pi that the user started in Windows Terminal has no ASB window name.
    home.put(USER, &fields);
    fields["wtWindow"] = json!("asb-pi-0f1e2d3c");
    home.put(ID, &fields);
    let mut reader = home.reader(Platform::Windows);
    let find = |name: &str| Ok((name == "wt").then(|| "C:\\wt.exe".to_owned()));
    reader.find_executable = Box::new(find);
    let found = home.load(&reader);
    assert!(thread(&found, ID).can_focus);
    assert_eq!((thread(&found, USER).can_focus, thread(&found, USER).live), (false, true));
    reader.find_executable = Box::new(|_| Ok(None));
    assert!(!thread(&home.load(&reader), ID).can_focus);

    let calls: RefCell<Vec<String>> = RefCell::default();
    type Find<'a> = &'a dyn Fn(&str) -> io::Result<Option<String>>;
    let focus = |id: &str, start_ticks: &str, find: Find, starts: bool| {
        let start = |program: &str, args: &[&str]| {
            calls.borrow_mut().push([&[program], args].concat().join(" "));
            if starts { Ok(()) } else { Err(io::Error::other("no wt")) }
        };
        focus_pi_in_windows_terminal(&home.records_dir, id, |_| Some(start_ticks.to_owned()), find, start)
    };
    assert_eq!(focus(ID, "777", &find, true), Ok(()));
    assert_eq!(calls.take(), ["C:\\wt.exe -w asb-pi-0f1e2d3c focus-tab --target 0"]);
    // A stale record, a bad ID, no window name, no wt, or a failed start: one error, and no other wt call.
    let none: Find = &|_| Ok(None);
    let broken: Find = &|_| Err(io::Error::other("no PATH"));
    for (id, start_ticks, find) in
        [(ID, "1", &find as Find), ("../x", "777", &find), (USER, "777", &find), (ID, "777", none), (ID, "777", broken)]
    {
        assert_eq!(focus(id, start_ticks, find, true).unwrap_err().0, PI_WT_FOCUS_ERROR);
    }
    assert!(calls.take().is_empty());
    assert_eq!(focus(ID, "777", &find, false).unwrap_err().0, PI_WT_FOCUS_ERROR);
}

#[test]
fn a_live_pi_row_with_no_focus_target_is_live_and_cannot_focus() {
    for platform in [Platform::Linux, Platform::Windows] {
        let home = Home::new();
        home.session("live.jsonl", &jsonl(&[header(ID)]));
        home.session("stale.jsonl", &jsonl(&[header("stale")]));
        // Live, but no kitty values and no Windows Terminal window name: no focus.
        home.put(ID, &json!({ "kittyWindowId": null, "kittyListenOn": null }));
        home.put("stale", &json!({ "piStartTicks": "1" }));
        let mut reader = home.reader(platform);
        reader.find_executable = Box::new(|_| Ok(Some("wt".to_owned())));
        let loaded = home.load(&reader);
        let live = |id: &str| (thread(&loaded, id).live, thread(&loaded, id).can_focus);
        assert_eq!([live(ID), live("stale")], [(true, false), (false, false)], "{platform:?}");
    }
}

// The next tests are not in the baseline.

#[test]
fn the_live_state_is_put_on_a_copy_of_the_kept_row() {
    let home = Home::new();
    let file = home.session("live.jsonl", &jsonl(&[header(ID), info("First")]));
    let reader = home.reader(Platform::Linux);
    let source = ReaderSource { data_dir: home.data_dir.clone(), ..ReaderSource::default() };
    let load = || SourceReader::load(&reader, &source, &FileScan::untrusted(), now()).unwrap();
    let first = load();
    home.put(ID, &json!({ "state": "working" }));
    // The kept row is not read again: its bytes are other ones now.
    home.session("live.jsonl", &jsonl(&[header(ID), info("Other")]));
    reader.invalidate(None);
    reader.retain_sources(&[]);
    let live = load();
    assert_eq!((status(&live.threads[0]).0, &*live.threads[0].title), ("working", "First"));
    assert!(!first.threads[0].live);
    fs::remove_file(join(&[&home.records_dir, &format!("{ID}.json")])).unwrap();
    assert!(Arc::ptr_eq(&load().threads[0], &first.threads[0]));
    // A changed row of the caller changes no kept row, and a row that the scan did not reach is not kept.
    assert_eq!(reader.load_sessions(&home.data_dir, now(), 0).unwrap().threads, []);
    assert_eq!(load().threads[0].title, "Other");
    // A load of another folder drops the rows too, and a load of a missing folder does not.
    home.session("live.jsonl", &jsonl(&[header(ID), info("Third")]));
    reader.load_sessions(&at(&home.folder, "none"), now(), 500).unwrap();
    assert_eq!(load().threads[0].title, "Other");
    reader.load_sessions(&home.records_dir, now(), 500).unwrap();
    assert_eq!(load().threads[0].title, "Third");
    assert_eq!(load().threads[0].pi_session_file, Some(file));
}

/// A file with a first line that is no JSON is read at each scan, and one with a bad header is not.
#[test]
fn only_a_file_with_a_json_first_line_is_kept() {
    let good = jsonl(&[header(ID)]);
    for (first, rows) in [("{", 1), ("{}", 0)] {
        let home = Home::new();
        let reader = home.reader(Platform::CURRENT);
        home.session("a.jsonl", &format!("{first:<width$}\n", width = good.len() - 1));
        assert_eq!(home.load(&reader).threads.len(), 0, "{first}");
        home.session("a.jsonl", &good);
        assert_eq!(home.load(&reader).threads.len(), rows, "{first}");
    }
}

#[test]
fn times_that_are_no_iso_texts() {
    let home = Home::new();
    let mut entries = [header(ID), user(9), user(2)];
    entries[0]["timestamp"] = json!("bad");
    home.session("a.jsonl", &jsonl(&entries));
    let loaded = home.load(&home.reader(Platform::CURRENT));
    // The last time wins, not the largest one.
    assert_eq!((loaded.threads[0].created_at_ms, loaded.threads[0].updated_at_ms), (0.0, minute_ms(2)));
    entries[2]["timestamp"] = json!(123);
    home.session("a.jsonl", &jsonl(&entries));
    let loaded = home.load(&home.reader(Platform::CURRENT));
    // `Date.parse('123')` is the start of the year 123 in the local time zone.
    assert_eq!(loaded.threads[0].updated_at_ms, date_parse("123").unwrap() as f64);
    assert!(loaded.threads[0].updated_at_ms < -58_000_000_000_000.0);
}

#[test]
fn the_files_of_pi_do_not_change_and_the_search_for_windows_terminal_runs_one_time() {
    let home = Home::new();
    for id in ["a", "b"] {
        home.session(&format!("{id}.jsonl"), &jsonl(&[header(id)]));
        home.put(id, &json!({ "wtWindow": "asb-pi-1" }));
    }
    let mut reader = home.reader(Platform::Windows);
    let searches = Arc::new(AtomicU32::new(0));
    let count = searches.clone();
    reader.find_executable = Box::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    });
    let contents = || {
        let files = [
            ("sessions/--work-demo--", "a.jsonl"),
            ("sessions/--work-demo--", "b.jsonl"),
            ("records", "a.json"),
            ("records", "b.json"),
        ];
        files.map(|(folder, name)| {
            let folder = at(&home.folder, folder);
            let info = fs::metadata(join(&[&folder, name])).unwrap();
            let names = asb_core::folder::read_dir_sorted(&folder).unwrap();
            (names, fs::read(join(&[&folder, name])).unwrap(), info.modified().unwrap())
        })
    };
    let before = contents();
    assert_eq!(home.load(&reader).threads.len(), 2);
    assert_eq!(searches.load(Ordering::Relaxed), 1);
    assert_eq!(contents(), before);
    // An error of the search fails the load.
    reader.find_executable = Box::new(|_| Err(io::Error::other("no PATH")));
    assert!(reader.load_sessions(&home.data_dir, now(), 500).is_err());
}

#[cfg(unix)]
#[test]
fn a_folder_or_a_file_that_cannot_be_read_is_skipped() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::new();
    let mode = |path: &str, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    let closed = home.session("closed.jsonl", &jsonl(&[header("closed")]));
    home.session("open.jsonl", &jsonl(&[header("open")]));
    let folder = at(&home.data_dir, "folder");
    write_file(at(&folder, "in.jsonl"), jsonl(&[header("in")]));
    set_file_time(at(&folder, "in.jsonl"), (now() - 1) as f64);
    mode(&closed, 0);
    mode(&folder, 0);
    let reader = home.reader(Platform::CURRENT);
    let ids = || home.load(&reader).threads.iter().map(|thread| thread.external_id.clone()).collect::<Vec<_>>();
    // Root can read every file.
    let is_root = fs::read(&closed).is_ok();
    let some = ids();
    mode(&closed, 0o600);
    mode(&folder, 0o700);
    if !is_root {
        assert_eq!(some, ["open"]);
    }
    // A failed read is not kept.
    assert_eq!(ids(), ["in", "closed", "open"]);
}

/// The entry D-37. The baseline keeps the half emoji, so its two IDs differ.
#[test]
fn two_ids_that_differ_only_in_a_lone_surrogate_are_one_id() {
    let home = Home::new();
    for (index, id) in [r"x\ud83d", r"x\ud83e", r"x\ud83d\ude00"].iter().enumerate() {
        let text = jsonl(&[header("<id>"), info("Name"), assistant(2, "stop")]).replace("<id>", id);
        home.session(&format!("{index}.jsonl"), &text);
    }
    let loaded = home.load(&home.reader(Platform::CURRENT));
    let mut ids: Vec<_> = loaded.threads.iter().map(|thread| (&*thread.id, &*thread.external_id)).collect();
    ids.sort_unstable();
    assert_eq!(ids, [("pi:x\u{fffd}", "x\u{fffd}"), ("pi:x\u{fffd}", "x\u{fffd}"), ("pi:x😀", "x😀")]);
}
