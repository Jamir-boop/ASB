//! `test/antigravity-data.test.mjs`, with the states of the board read from the thread. The row of the board, the pending tracker, the agy
//! source, and the interval of the approval watch are in the engine part; the records folder and the Windows process calls are in
//! `tests/baseline/antigravity_data.rs` and `antigravity_focus.rs`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::os::unix::fs::symlink;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use asb_core::agy::request::{AnswerItem, Approval, Decision, KeyOutcome, Question};
use asb_core::agy::rows::{AgyReader, AgyRowState, ScreenState, agy_thread, agy_working_child_counts};
use asb_core::agy::screen::{
    AGY_NO_FORM, ApprovalWatch, KittyTools, WatchStep, agy_approval_shown, agy_screen_interrupted, answer_agy_in_kitty,
    approve_agy_in_kitty, match_agy_approval_screen,
};
use asb_core::platform::Platform;
use asb_core::process::RunError;
use asb_core::reader::{Loaded, ProviderStatus};
use asb_core::safe_file::set_mode;
use asb_core::thread::Thread;
use serde_json::{Value, json};

use super::place::{Calls, Place, actions, approval, keys, kitty_tools, other, question, record_of, selected};
use crate::support::{at, names};

/// 2026-11-22T12:00:00Z
const NOW: i64 = 1_795_348_800_000;
const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;

pub fn id(number: u32) -> String {
    format!("{number:08}-a221-41ba-96c9-1c571ac0565b")
}

struct Fixture {
    place: Place,
}

impl Fixture {
    /// A home with a live agy 400 in kitty 300.
    fn new() -> Self {
        Self { place: Place::new(&[(300, "kitty", 1), (400, "agy", 300)]) }
    }

    fn put(&self, number: u32, changes: Value) {
        let record = json!({
            "conversationId": id(number), "workspace": at(&self.place.home, "ws"), "state": "working", "stateAtMs": NOW - MINUTE,
            "createdAtMs": NOW - 5 * MINUTE, "agyPid": 400, "agyStartTicks": "4377321", "kittyWindowId": "1",
        });
        self.place.put(&id(number), record, changes);
    }

    /// `put` with a kitty that has remote control, in the window of this number.
    fn put_kitty(&self, number: u32, changes: Value) {
        let mut fields = json!({
            "stateAtMs": NOW - 30_000, "kittyWindowId": number.to_string(), "kittyPid": "300", "kittyListenOn": "unix:@kitty-300",
        });
        fields.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        self.put(number, fields);
    }

    fn files(&self) -> Vec<String> {
        names(&self.place.records)
    }

    fn file(&self, number: u32, extension: &str) -> String {
        at(&self.place.records, &format!("{}.{extension}", id(number)))
    }

    /// The tools of a load that must not call kitty.
    fn no_kitty<'a>(&self, calls: &'a Calls) -> KittyTools<'a> {
        kitty_tools(&self.place.home(), &self.place.proc, calls, || panic!("no kitty call"), |_, _| panic!("no key"))
    }

    fn load_on(&self, platform: Platform, now_ms: i64) -> Loaded {
        let calls = Calls::default();
        let mut tools = self.no_kitty(&calls);
        if platform.is_windows() {
            tools.start_of = Box::new(|_| panic!("no PID to check"));
        }
        AgyReader::new(platform, tools).load_folder(&self.place.records, now_ms).unwrap()
    }

    fn load_at(&self, now_ms: i64) -> BTreeMap<String, Arc<Thread>> {
        by_id(&self.load_on(Platform::Linux, now_ms))
    }

    fn load(&self) -> BTreeMap<String, Arc<Thread>> {
        self.load_at(NOW)
    }
}

fn by_id(loaded: &Loaded) -> BTreeMap<String, Arc<Thread>> {
    loaded.threads.iter().map(|thread| (thread.external_id.clone(), thread.clone())).collect()
}

/// The state that the board gives this thread.
fn state(thread: &Thread) -> &str {
    match &thread.agy_status {
        Some(status) => status.state,
        None if thread.lifecycle_running == Some(true) => "working",
        None => "idle",
    }
}

fn reason(thread: &Thread) -> &str {
    thread.agy_status.as_ref().map_or("", |status| &status.reason)
}

#[test]
fn windows_rows_without_a_pid_show_hook_state_until_quiet_and_are_removed_after_seven_days() {
    let fixture = Fixture::new();
    fixture.put(1, json!({ "agyPid": null, "agyStartTicks": null }));
    fs::write(fixture.file(1, "title"), "Windows title").unwrap();
    set_mode(fixture.file(1, "title"), 0o644).unwrap();
    let load = |now_ms| fixture.load_on(Platform::Windows, now_ms).threads;
    let working = &load(NOW)[0];
    assert_eq!(working.title, "Windows title");
    assert_eq!((working.lifecycle_running, &working.agy_status, working.can_focus), (Some(true), &None, false));
    assert_eq!(state(&load(NOW + 11 * MINUTE)[0]), "unknown");
    assert_eq!(load(NOW + 7 * DAY).len(), 0);
    assert_eq!(fixture.files().len(), 0);
}

/// No baseline test of its own: `loadAntigravityDashboard` drops the old answers of `windowsProcessStart`.
#[test]
fn a_windows_load_drops_the_start_times_of_60_s_and_older_but_not_a_pending_one() {
    use asb_core::process::windows_process_start;

    let name = "part_agy_mcode::antigravity_data::a_windows_load_drops_the_start_times_of_60_s_and_older_but_not_a_pending_one";
    // The answers belong to the process, and the test of `windows_process_start` counts its calls.
    if crate::support::in_own_process(name, &[]).is_none() {
        return;
    }
    let fixture = Fixture::new();
    let load = |platform, now_ms| drop(fixture.load_on(platform, now_ms));
    let start = |ticks: &str, during: &(dyn Fn() + Sync)| {
        let fake = crate::support::FakeRun::new(|_| {
            during();
            Some(format!("{ticks}\r\n"))
        });
        windows_process_start(601, |_| true, &|program, args, options| fake.run(program, args, options), NOW).unwrap()
    };
    assert_eq!(start("1", &|| load(Platform::Windows, NOW + DAY)), "1");
    assert_eq!(start("2", &|| ()), "1", "a pending answer stays");
    load(Platform::Windows, NOW + MINUTE - 1);
    load(Platform::Linux, NOW + DAY);
    assert_eq!(start("3", &|| ()), "1");
    // Then the clock goes back.
    load(Platform::Windows, NOW + MINUTE);
    assert_eq!(start("4", &|| ()), "4");
}

/// No baseline test of its own: libuv makes the call again (D-43).
#[cfg(target_os = "linux")]
#[test]
fn an_old_record_goes_with_its_title_when_the_disk_interrupts_the_delete() {
    let name =
        "part_agy_mcode::antigravity_data::an_old_record_goes_with_its_title_when_the_disk_interrupts_the_delete";
    if crate::runtime_text::with_each_change_interrupted(name).is_none() {
        return;
    }
    let fixture = Fixture::new();
    fixture.put(1, json!({ "agyPid": null, "agyStartTicks": null }));
    fs::write(fixture.file(1, "title"), "Old title").unwrap();
    assert_eq!(fixture.load_on(Platform::Linux, NOW + 7 * DAY).threads.len(), 0);
    assert_eq!(fixture.files().len(), 0);
}

#[test]
fn each_live_state_gives_its_row_status() {
    let fixture = Fixture::new();
    for (number, state) in [(1, "idle"), (2, "working"), (3, "question"), (4, "done"), (5, "failed")] {
        fixture.put(number, json!({ "state": state }));
    }
    let rows = fixture.load();
    let at_ms = (NOW - MINUTE) as f64;
    let row = &rows[&id(2)];
    let texts = [&row.id, &row.provider, &row.provider_label, &row.surface, &row.title, &row.cwd, &row.app_deep_link];
    let cwd = at(&fixture.place.home, "ws");
    let wanted = [&*format!("agy:{}", id(2)), "antigravity", "Antigravity CLI", "cli", "ws · 00000002", &cwd, ""];
    assert_eq!(texts, wanted);
    assert_eq!((row.can_open, row.lifecycle_running, row.agent_activity_at_ms), (false, Some(true), Some(at_ms)));
    assert_eq!((row.latest_lifecycle_at_ms, &row.agy_status), (at_ms, &None));
    let idle = &rows[&id(1)];
    assert_eq!((idle.lifecycle_running, idle.cli_no_transcript, &idle.agy_status), (None, true, &None));
    let question = &rows[&id(3)];
    assert_eq!(
        (state(question), question.lifecycle_running, question.awaiting_permission),
        ("waiting", Some(true), false)
    );
    assert_eq!((question.user_question_blocking, question.awaiting_user_input), (true, true));
    assert_eq!((question.latest_user_question_at_ms, question.latest_blocking_question_at_ms), (at_ms, at_ms));
    for (number, kind) in [(4, "task_complete"), (5, "failed")] {
        let row = &rows[&id(number)];
        assert_eq!((row.lifecycle_running, &*row.latest_lifecycle_kind, &row.agy_status), (Some(false), kind, &None));
        assert_eq!((row.latest_lifecycle_at_ms, row.latest_task_ended_at_ms), (at_ms, at_ms));
    }
}

#[test]
fn an_agy_subagent_names_its_parent() {
    let fixture = Fixture::new();
    fixture.put(1, json!({ "state": "idle" }));
    fixture.put(2, json!({ "parentConversationId": id(1), "agentName": "research" }));
    fixture.put(3, json!({ "parentConversationId": id(4) }));
    let rows = fixture.load();
    let shown = |number| {
        let row = &rows[&id(number)];
        (row.is_subagent, row.parent_thread_id.clone(), row.agent_nickname.as_str(), row.title.as_str())
    };
    assert_eq!(shown(1), (false, String::new(), "", "ws · 00000001"));
    assert_eq!(shown(2), (true, format!("agy:{}", id(1)), "research", "research"));
    assert_eq!(shown(3), (true, format!("agy:{}", id(4)), "", "ws · 00000003"));
    for state in ["working", "failed"] {
        fixture.put(2, json!({ "parentConversationId": id(1), "agentName": "research", "state": state }));
        let parent = &fixture.load()[&id(1)];
        assert_eq!((parent.lifecycle_running, &*parent.latest_lifecycle_kind), (None, ""), "{state}");
    }
}

#[test]
fn a_root_counts_its_working_subagents_in_background_agents() {
    let fixture = Fixture::new();
    fixture.put(1, json!({ "state": "idle" }));
    fixture.put(2, json!({ "state": "idle" }));
    let count = |number| fixture.load()[&id(number)].background_agents;
    let child = |number, state: &str, pid| {
        fixture.put(number, json!({ "state": state, "agyPid": pid, "parentConversationId": id(1) }))
    };
    assert_eq!(count(1), 0, "no child");
    child(10, "working", 400);
    assert_eq!(count(1), 1);
    child(11, "question", 400);
    assert_eq!(count(1), 2);
    assert_eq!(count(2), 0, "a child of another root does not count");
    child(11, "done", 400);
    assert_eq!(count(1), 1, "a done child does not count");
    child(11, "working", 401);
    assert_eq!(count(1), 1, "a child that is not live does not count");
    child(12, "working", 400);
    assert_eq!(count(1), 2);
    assert_eq!(count(10), 0, "a row that is not a card gets no count");
    // An interrupted child has an idle status; a child that ended during a question has an unknown status. Neither counts.
    let row = |number, state: &str, live, interrupted| {
        let record = json!({
            "conversationId": id(number), "workspace": "/w", "state": state, "stateAtMs": NOW, "createdAtMs": NOW - MINUTE,
            "parentConversationId": id(1),
        });
        let screen = ScreenState { interrupted, form_shown: None };
        agy_thread(&record_of(&record), &AgyRowState { live, now_ms: NOW as f64, screen, ..AgyRowState::default() })
    };
    let interrupted = row(12, "working", true, true);
    assert_eq!(state(&interrupted), "idle");
    let children = [interrupted, row(13, "working", false, false), row(14, "question", true, false)];
    assert_eq!(agy_working_child_counts(&children), HashMap::from([(format!("agy:{}", id(1)), 1)]));
}

#[test]
fn a_record_whose_agy_ended_or_whose_pid_was_reused_is_not_live() {
    let fixture = Fixture::new();
    fixture.put(1, json!({ "state": "working", "agyPid": 401, "agyStartTicks": "1" }));
    fixture.put(2, json!({ "state": "question", "agyStartTicks": "999" }));
    fixture.put(3, json!({ "state": "idle", "agyPid": null, "agyStartTicks": null }));
    fixture.put(4, json!({ "state": "done", "agyPid": 401, "agyStartTicks": "1" }));
    fixture.put(5, json!({ "state": "failed", "agyPid": 401, "agyStartTicks": "1" }));
    let rows = fixture.load();
    for number in [1, 2] {
        let row = &rows[&id(number)];
        assert_eq!((state(row), reason(row)), ("unknown", "The agy process ended during a task."));
        assert_eq!((row.cli_process_ended, row.latest_task_ended_at_ms), (false, 0.0));
    }
    for number in [3, 4, 5] {
        let row = &rows[&id(number)];
        assert_eq!((state(row), reason(row)), ("idle", "The agy process ended."));
    }
    let ended = |number| (&*rows[&id(number)].latest_lifecycle_kind, rows[&id(number)].latest_task_ended_at_ms);
    assert_eq!(ended(4), ("task_complete", (NOW - MINUTE) as f64));
    assert_eq!(ended(5), ("failed", (NOW - MINUTE) as f64));
}

fn set_time(file: &str, at_ms: i64) {
    let time = UNIX_EPOCH + Duration::from_millis(at_ms.cast_unsigned());
    File::options().write(true).open(file).unwrap().set_modified(time).unwrap();
}

#[test]
fn an_agy_turn_with_no_newer_signal_becomes_unknown_after_ten_minutes() {
    let fixture = Fixture::new();
    let folder = at(&fixture.place.home, &format!(".gemini/antigravity-cli/brain/{}", id(2)));
    fs::create_dir_all(&folder).unwrap();
    let transcript = at(&folder, "transcript.jsonl");
    fs::write(&transcript, "").unwrap();
    set_time(&transcript, NOW - 20_000);
    // Off the 30 s grid, so the quiet deadline is the next check.
    let old = NOW - 10 * MINUTE - 3_000;
    fixture.put(1, json!({ "event": "PreInvocation", "stateAtMs": old }));
    fixture.put(2, json!({ "stateAtMs": old, "transcriptMtimePath": transcript }));
    fixture.put(3, json!({ "stateAtMs": old, "background": true }));
    fixture.put(4, json!({ "state": "question", "stateAtMs": NOW - 11 * MINUTE }));
    let state_at = |number, now_ms| state(&fixture.load_at(now_ms)[&id(number)]).to_owned();
    let quiet = &fixture.load()[&id(1)];
    assert_eq!((state(quiet), reason(quiet)), ("unknown", "No news from the agy session for 10 minutes."));
    assert_eq!(quiet.latest_task_ended_at_ms, 0.0);
    assert_eq!([2, 3, 4].map(|number| state_at(number, NOW)), ["working", "working", "waiting"]);
    assert_eq!(state_at(4, NOW + 7 * 60 * MINUTE), "waiting");
    let early = fixture.load_at(NOW - 8_000);
    let checks: Vec<f64> = early.values().map(|thread| thread.cli_process_check_at_ms).collect();
    assert_eq!(checks, [old + 10 * MINUTE, NOW, NOW, NOW].map(|at_ms| at_ms as f64));
    assert_eq!(state_at(1, old + 10 * MINUTE), "working");
    assert_eq!(state_at(1, old + 10 * MINUTE + 1), "unknown");
    assert_eq!(state_at(3, NOW + 20 * MINUTE), "working");
    set_time(&transcript, NOW + 2 * MINUTE);
    assert_eq!(state_at(2, NOW + 2 * MINUTE), "working");
    fixture.put(1, json!({ "state": "done", "event": "Stop", "stateAtMs": NOW + MINUTE }));
    let done = &fixture.load_at(NOW + MINUTE)[&id(1)];
    assert_eq!((state(done), done.latest_task_ended_at_ms), ("idle", (NOW + MINUTE) as f64));
}

const INTERRUPTED: &str = "  ⎿  Interrupted · What should Antigravity CLI do instead?";
const PROMPT: &str = "\n\n──────────────────────────────\n> \n──────────────────────────────\n  ? for shortcuts";
const WORKING: &str = "  ⎿  Running command...";
const FORM: &str = "Question 1/2: Pick a made-up fruit\n\n> 1. Kiwi\n  2. Plum\n  3. Write-in...\n\n  ↑/↓ Navigate · enter Select · esc Skip";

#[test]
fn the_kitty_screen_proves_an_interrupt_only_above_its_current_empty_prompt() {
    let draft = PROMPT.replace("> ", "> \n draft");
    for (screen, interrupted) in [
        (format!("● Tool\n{INTERRUPTED}{PROMPT}"), true),
        (format!("● Tool\n  ⎿  User declined the tool call\n{INTERRUPTED}{PROMPT}"), true),
        (format!("● Tool\n{WORKING}{PROMPT}"), false),
        (format!("{INTERRUPTED}\n> Please continue\n● Shell\n{WORKING}{PROMPT}"), false),
        (format!("{INTERRUPTED}{PROMPT}\n> Please continue\n● Shell"), false),
        (format!("{INTERRUPTED}\n> My draft"), false),
        (format!("{INTERRUPTED}{draft}"), false),
        (INTERRUPTED.to_owned(), false),
    ] {
        assert_eq!(agy_screen_interrupted(&screen), interrupted, "{screen}");
    }
}

/// A made-up kitty for the reader: `screen` gives the text of a window, and the windows that were read are kept.
fn reader_tools<'a>(
    fixture: &Fixture,
    calls: &'a Mutex<Vec<String>>,
    waits: &'a Mutex<Vec<Duration>>,
    screen: impl Fn(&str) -> Result<String, RunError> + Send + Sync + 'a,
) -> KittyTools<'a> {
    KittyTools {
        home: fixture.place.home(),
        proc_dir: fixture.place.proc.clone(),
        start_of: Box::new(super::place::start_of),
        exec: Box::new(move |args, input| {
            let window = args[5].strip_prefix("id:").unwrap();
            let match_window = args[5];
            let wanted = ["@", "--to", "unix:@kitty-300", "get-text", "--match", match_window, "--extent", "screen"];
            assert_eq!((args, input), (&wanted[..], None));
            calls.lock().unwrap().push(window.to_owned());
            screen(window)
        }),
        wait: Box::new(|time| waits.lock().unwrap().push(time)),
    }
}

/// The sorted windows that were read since the last look.
fn read_windows(calls: &Mutex<Vec<String>>) -> String {
    let mut windows = std::mem::take(&mut *calls.lock().unwrap());
    windows.sort_unstable();
    windows.concat()
}

#[test]
fn a_quiet_foreground_agy_row_reads_its_verified_kitty_screen_at_most_once_per_30_seconds() {
    let fixture = Fixture::new();
    fixture.put_kitty(1, json!({}));
    fixture.put_kitty(2, json!({}));
    fixture.put_kitty(3, json!({ "agyStartTicks": "999" }));
    fixture.put_kitty(4, json!({ "background": true }));
    fixture.put(5, json!({ "stateAtMs": NOW - 30_000 }));
    fixture.put_kitty(6, json!({}));
    fixture.put_kitty(7, json!({ "state": "question" }));
    fixture.put_kitty(8, json!({ "kittyPid": "400" }));
    let (calls, waits) = (Mutex::default(), Mutex::default());
    let tools = reader_tools(&fixture, &calls, &waits, |window| match window {
        "6" => Err(RunError::default()),
        "7" => Ok(format!("● Synthetic private text\n{FORM}")),
        _ => Ok(format!("● Synthetic private text\n{}{PROMPT}", if window == "1" { INTERRUPTED } else { WORKING })),
    });
    let reader = AgyReader::new(Platform::Linux, tools);
    let scan = |now_ms| by_id(&reader.load_folder(&fixture.place.records, now_ms).unwrap());
    let before = scan(NOW - 1);
    assert_eq!(read_windows(&calls), "");
    assert_eq!(state(&before[&id(1)]), "working");
    let both = std::thread::scope(|scope| {
        [NOW, NOW + 1].map(|now_ms| scope.spawn(move || scan(now_ms))).map(|scan| scan.join().unwrap())
    });
    assert_eq!(read_windows(&calls), "1267");
    for data in &both {
        let states: Vec<&str> = data.values().map(|thread| state(thread)).collect();
        assert_eq!(states, ["idle", "working", "unknown", "working", "working", "working", "waiting", "working"]);
        assert!(!format!("{data:?}").contains("Synthetic private text"));
    }
    let stopped = &both[0][&id(1)];
    assert_eq!((reason(stopped), &*stopped.latest_lifecycle_kind), ("The agy turn was interrupted.", "turn_aborted"));
    assert_eq!((stopped.lifecycle_running, stopped.latest_task_ended_at_ms), (Some(false), 0.0));
    assert_eq!(state(&scan(NOW + 29_999)[&id(1)]), "idle");
    assert_eq!(read_windows(&calls), "");
    // New activity invalidates the cached interruption but does not bypass the screen rate limit.
    fixture.put_kitty(1, json!({ "stateAtMs": NOW + 1 }));
    assert_eq!(state(&scan(NOW + 29_999)[&id(1)]), "working");
    assert_eq!(read_windows(&calls), "");
    assert_eq!(state(&scan(NOW + 3 * MINUTE)[&id(2)]), "working");
    assert_eq!(read_windows(&calls), "1267");
    assert_eq!(state(&scan(NOW + 10 * MINUTE)[&id(5)]), "unknown");
}

#[test]
fn a_foreground_agy_question_reads_its_screen_for_the_answer_form_and_says_no_form_only_after_two_reads() {
    let fixture = Fixture::new();
    let text = |shown: &str| Some(format!("● Synthetic private text\n{shown}"));
    let form = || text(FORM);
    let plain = || text(&format!("{WORKING}{PROMPT}"));
    let stopped = || text(&format!("{INTERRUPTED}{PROMPT}"));
    // 1 form, 2 no form twice, 3 form on the second read, 4 interrupt, 5 read error, 6 second read error, 7 interrupt on the second read.
    let screens: [(u32, Vec<Option<String>>); 7] = [
        (1, vec![form()]),
        (2, vec![plain(), plain()]),
        (3, vec![plain(), form()]),
        (4, vec![stopped()]),
        (5, vec![None]),
        (6, vec![plain(), None]),
        (7, vec![plain(), stopped()]),
    ];
    for (number, _) in &screens {
        fixture.put_kitty(*number, json!({ "state": "question" }));
    }
    let screens: HashMap<String, VecDeque<Option<String>>> =
        screens.into_iter().map(|(number, screens)| (number.to_string(), screens.into())).collect();
    let (screens, calls, waits) = (Mutex::new(screens), Mutex::default(), Mutex::default());
    let tools = reader_tools(&fixture, &calls, &waits, |window| {
        let next = screens.lock().unwrap().get_mut(window).unwrap().pop_front().unwrap();
        next.ok_or_else(RunError::default)
    });
    let reader = AgyReader::new(Platform::Linux, tools);
    let check = |now_ms| {
        let rows = by_id(&reader.load_folder(&fixture.place.records, now_ms).unwrap());
        for number in [1, 2, 3, 5, 6] {
            let row = &rows[&id(number)];
            let asks = (state(row), row.user_question_blocking, row.awaiting_user_input);
            assert_eq!(asks, ("waiting", true, true), "row {number}");
            // No form on both reads keeps the question and says why the phone cannot answer.
            let (reason_text, unavailable) = if number == 2 {
                (AGY_NO_FORM, Some(AGY_NO_FORM))
            } else {
                ("The current tool is waiting for an answer.", None)
            };
            assert_eq!((reason(row), row.question_unavailable.as_deref()), (reason_text, unavailable), "row {number}");
        }
        // An interrupt (on the first or the second read) ends the question: idle, turn_aborted, and no question flags.
        for number in [4, 7] {
            let row = &rows[&id(number)];
            assert_eq!((state(row), reason(row)), ("idle", "The agy turn was interrupted."), "row {number}");
            assert_eq!((row.lifecycle_running, &*row.latest_lifecycle_kind), (Some(false), "turn_aborted"));
            assert_eq!((row.user_question_blocking, row.awaiting_user_input), (false, false));
            assert_eq!((row.latest_blocking_question_at_ms, row.latest_user_question_at_ms), (0.0, 0.0));
            assert_eq!(row.question_unavailable, None);
        }
        assert!(!format!("{rows:?}").contains("Synthetic private text"));
    };
    check(NOW);
    assert_eq!(read_windows(&calls), "12233456677");
    assert_eq!(*waits.lock().unwrap(), [Duration::from_secs(1); 4]);
    // The kept result counts until the next check time: no new read.
    check(NOW + 29_999);
    assert_eq!(read_windows(&calls), "");
}

#[test]
fn bad_files_are_skipped_at_most_500_files_are_read_and_old_records_that_are_not_live_are_removed() {
    let fixture = Fixture::new();
    fixture.put(1, json!({}));
    fixture.place.write(&format!("{}.json", id(2)), "not json");
    fixture.put(3, json!({ "extra": "x" }));
    fixture.put(4, json!({ "conversationId": id(5) }));
    fixture.put(6, json!({ "workspace": "relative" }));
    fixture.put(7, json!({ "state": "asleep" }));
    fixture.put(8, json!({ "kittyListenOn": "tcp:localhost:1" }));
    fixture.put(9, json!({ "transcriptMtimePath": "/etc/passwd" }));
    fixture.put(10, json!({ "pad": "x".repeat(20_000) }));
    symlink(fixture.file(1, "json"), fixture.file(11, "json")).unwrap();
    fixture.place.write("notes.json", "{}");
    fixture.put(15, json!({ "parentConversationId": "../bad-id" }));
    fixture.put(16, json!({ "parentConversationId": id(16).to_uppercase() }));
    fixture.put(17, json!({ "agentName": "orphan name" }));
    fixture.put(18, json!({ "parentConversationId": id(1), "agentName": "bad\u{7f}name" }));
    let shown = || fixture.load().into_keys().collect::<Vec<_>>();
    assert_eq!(shown(), [id(1)]);
    fixture.put(12, json!({ "agyPid": 401, "stateAtMs": NOW - 8 * DAY }));
    fixture.put(13, json!({ "stateAtMs": NOW - 8 * DAY }));
    fixture.put(14, json!({ "agyPid": 401, "stateAtMs": NOW - 6 * DAY }));
    assert_eq!(shown(), [id(1), id(13), id(14)]);
    assert!(!fixture.files().contains(&format!("{}.json", id(12))));
    fs::remove_dir_all(&fixture.place.records).unwrap();
    fs::create_dir(&fixture.place.records).unwrap();
    for number in 1..=501 {
        fixture.put(number, json!({}));
    }
    assert_eq!(fixture.load().len(), 500);
    let calls = Calls::default();
    let reader = AgyReader::new(Platform::Linux, fixture.no_kitty(&calls));
    let provider = reader.load_folder(&at(&fixture.place.home, "none"), NOW).unwrap().provider;
    assert_eq!((provider.installed, provider.status, &*provider.message), (false, ProviderStatus::Missing, ""));
}

/// Not in a baseline test: a JSON `null` in an optional field is a bad record, the last one of two equal keys counts, and an empty workspace
/// gives a title with only the short ID.
#[test]
fn a_null_field_is_refused_the_last_equal_key_counts_and_an_empty_workspace_has_a_title() {
    let fixture = Fixture::new();
    fixture.put(1, json!({ "workspace": "" }));
    let text = fs::read_to_string(fixture.file(1, "json")).unwrap();
    let open = text.strip_suffix('}').unwrap().replace(&id(1), &id(2));
    fixture.place.write(&format!("{}.json", id(2)), &format!("{open},\"agentName\":null}}"));
    fixture.place.write(&format!("{}.json", id(3)), &format!("{},\"state\":\"idle\"}}", open.replace(&id(2), &id(3))));
    let rows = fixture.load();
    assert_eq!(rows.keys().cloned().collect::<Vec<_>>(), [id(1), id(3)]);
    assert_eq!(rows[&id(1)].title, " · 00000001");
    assert_eq!((state(&rows[&id(1)]), state(&rows[&id(3)])), ("working", "idle"));
}

#[test]
fn loader_uses_valid_title_falls_back_on_bad_mode_symlink_size_content_ignores_orphan_title_and_removes_title_with_old_records()
 {
    let fixture = Fixture::new();
    let title = |number: u32, text: &str| fixture.place.write(&format!("{}.title", id(number)), text);
    for number in 1..=5 {
        fixture.put(number, json!({}));
    }
    title(1, "asb-agy-w");
    title(2, "wrong-mode");
    set_mode(fixture.file(2, "title"), 0o644).unwrap();
    symlink(fixture.file(1, "title"), fixture.file(3, "title")).unwrap();
    title(4, &"x".repeat(1025));
    title(5, "bad\u{7}title");
    // A title with no record, and one of an old record that is not live: that pair goes.
    title(6, "orphan-title");
    fixture.put(7, json!({ "agyPid": 401, "stateAtMs": NOW - 8 * DAY }));
    title(7, "old-title");
    let titles: Vec<String> = fixture.load().values().map(|thread| thread.title.clone()).collect();
    assert_eq!(titles, ["asb-agy-w", "ws · 00000002", "ws · 00000003", "ws · 00000004", "ws · 00000005"]);
    let files = fixture.files();
    assert!(!files.contains(&format!("{}.json", id(7))) && !files.contains(&format!("{}.title", id(7))));
}

/// Runs one answer; `handler` gets the action and the last argument of each call, and gives the screen.
fn answer(
    fixture: &Fixture,
    questions: &[Question],
    items: &[AnswerItem],
    handler: impl FnMut(&str, &str) -> String + Send,
) -> (KeyOutcome, Vec<Vec<String>>) {
    let (calls, handler) = (Calls::default(), Mutex::new(handler));
    let mut tools = fixture.no_kitty(&calls);
    let records = &calls;
    tools.exec = Box::new(move |args, input| {
        records.add(args, input);
        Ok((handler.lock().unwrap())(args[3], args.last().unwrap()))
    });
    let result = answer_agy_in_kitty(&fixture.place.records, &id(1), questions, items, &tools);
    drop(tools);
    (result, calls.take())
}

fn form(number: usize, total: usize, question: &Question) -> String {
    let label = |at: usize| question.options[at].to_string_lossy();
    format!(
        "Question {number}/{total}: {}\n\n> 1. {}\n  2. {}\n  3. Write-in...\n\n  ↑/↓ Navigate · enter Select · esc Skip",
        question.question.to_string_lossy(),
        label(0),
        label(1)
    )
}

fn toppings_form(question: &Question, checked: &[usize]) -> String {
    let row = |(at, label): (usize, &asb_core::js::Units)| {
        let (cursor, mark) = (if at == 0 { "> " } else { "  " }, if checked.contains(&(at + 1)) { "x" } else { " " });
        format!("{cursor}{}. [{mark}] {}\n", at + 1, label.to_string_lossy())
    };
    let rows: String = question.options.iter().enumerate().map(row).collect();
    let text = question.question.to_string_lossy();
    format!("Question 1/1: {text}\n\n{rows}  4. Write-in...\n\n  ↑/↓ Navigate · space Toggle · enter Submit")
}

#[test]
fn answer_agy_in_kitty_verifies_screens_and_types_single_multi_question_write_in_multi_select_and_refuses_mismatch_gone_newline()
 {
    let fixture = Fixture::new();
    let record = |state: &str| fixture.put_kitty(1, json!({ "state": state, "kittyWindowId": "2" }));
    record("question");
    let fruit = question("ASB probe: pick a fruit", &["Kiwi", "Plum"], false);
    let size = question("ASB probe: pick a size", &["Small", "Large"], false);
    let toppings = question("ASB probe: pick toppings", &["Salt", "Pepper", "Lime"], true);
    let (one, both, many) = ([fruit.clone()], [fruit.clone(), size.clone()], [toppings.clone()]);

    // 1. A single digit.
    let (result, calls) = answer(&fixture, &one, &[selected(&["Plum"])], |_, _| form(1, 1, &fruit));
    assert_eq!((result, actions(&calls)), (KeyOutcome::Done, vec!["get-text", "send-text"]));
    assert_eq!(keys(&calls), ["send-text -- 2"]);

    // 2. Two questions.
    let mut step = 1;
    let (result, calls) = answer(&fixture, &both, &[selected(&["Kiwi"]), selected(&["Large"])], |action, _| {
        step += usize::from(action == "send-text");
        if step == 1 { form(1, 2, &fruit) } else { form(2, 2, &size) }
    });
    assert_eq!((result, actions(&calls)), (KeyOutcome::Done, vec!["get-text", "send-text", "get-text", "send-text"]));
    assert_eq!(keys(&calls), ["send-text -- 1", "send-text -- 2"]);

    // 3. A Write-in of a single choice, and 3b. one that agy folds into a paste marker: Enter only when the count fits the text.
    let write_in = |text: &str, shown: &str| {
        let mut screen = form(1, 1, &fruit);
        answer(&fixture, &one, &[other(text)], |action, last| {
            if (action, last) == ("send-text", "3") {
                screen = "Your answer:\n".to_owned();
            } else if action == "send-text" {
                screen = format!("Your answer:\n{shown}");
            }
            screen.clone()
        })
    };
    let (result, calls) = write_in("Teal, with a comma", "Teal, with a comma");
    let wanted = ["send-text -- 3", "send-text --bracketed-paste=enable -- Teal, with a comma", "send-key enter"];
    assert_eq!((result, keys(&calls)), (KeyOutcome::Done, wanted.map(str::to_owned).to_vec()));
    assert_eq!(actions(&calls), ["get-text", "send-text", "get-text", "send-text", "get-text", "send-key"]);
    let long = "Teal with a synthetic comma, ".repeat(6).trim().to_owned();
    for (marker, sent) in [
        (format!("[Pasted text #1 {} chars]", long.len()), KeyOutcome::Done),
        (format!("[Pasted text #1 {} chars]", long.len() - 40), KeyOutcome::Failed),
        ("[Pasted text #1 +13 lines]".to_owned(), KeyOutcome::Failed),
    ] {
        let (result, calls) = write_in(&long, &format!("> {marker}\n"));
        assert_eq!(result, sent, "{marker}");
        assert_eq!(actions(&calls).contains(&"send-key"), sent == KeyOutcome::Done, "{marker}");
    }

    // 4. A multiple choice without a Write-in.
    let mut checked = Vec::new();
    let (result, calls) = answer(&fixture, &many, &[selected(&["Salt", "Lime"])], |action, last| {
        if action == "send-text" {
            checked.push(last.parse().unwrap());
        }
        toppings_form(&toppings, &checked)
    });
    assert_eq!(
        (result, keys(&calls)),
        (KeyOutcome::Done, ["send-text -- 1", "send-text -- 3", "send-key enter"].map(str::to_owned).to_vec())
    );
    assert_eq!(actions(&calls), ["get-text", "send-text", "get-text", "send-text", "get-text", "send-key"]);

    // 5. With a Write-in.
    let (mut checked, mut field) = (Vec::new(), None);
    let item = AnswerItem { selected: selected(&["Salt", "Lime"]).selected, other: other("Chili").other };
    let (result, calls) = answer(&fixture, &many, &[item], |action, last| {
        match (action, last, &field) {
            ("send-text", "4", _) => field = Some(String::new()),
            ("send-text", text, Some(_)) => field = Some(text.to_owned()),
            ("send-text", digit, None) => checked.push(digit.parse().unwrap()),
            _ => {}
        }
        field.as_ref().map_or_else(|| toppings_form(&toppings, &checked), |text| format!("Your answer:\n{text}"))
    });
    assert_eq!(result, KeyOutcome::Done);
    let wanted = [
        "send-text -- 1",
        "send-text -- 3",
        "send-text -- 4",
        "send-text --bracketed-paste=enable -- Chili",
        "send-key enter",
    ];
    assert_eq!(keys(&calls), wanted);
    let reads = actions(&calls);
    assert_eq!((reads.len(), reads.iter().step_by(2).filter(|action| **action == "get-text").count()), (10, 5));

    // 6. A screen with other options types nothing.
    let wrong = form(1, 1, &size).replace("pick a size", "pick a fruit");
    let (result, calls) = answer(&fixture, &one, &[selected(&["Kiwi"])], |_, _| wrong.clone());
    assert_eq!((result, actions(&calls)), (KeyOutcome::Failed, vec!["get-text"]));

    // 7. No form on the screen, and a record that is no longer a question.
    let (result, calls) = answer(&fixture, &one, &[selected(&["Kiwi"])], |_, _| "normal prompt\n> ".to_owned());
    assert_eq!((result, actions(&calls)), (KeyOutcome::NoForm, vec!["get-text"]));
    record("working");
    let (result, calls) = answer(&fixture, &one, &[selected(&["Kiwi"])], |_, _| form(1, 1, &fruit));
    assert_eq!((result, calls.len()), (KeyOutcome::Closed, 0));
    record("question");

    // 8. A new line in the text is refused before anything is typed.
    let (result, calls) = answer(&fixture, &one, &[other("line1\nline2")], |_, _| form(1, 1, &fruit));
    assert_eq!((result, calls.len()), (KeyOutcome::Failed, 0));
}

/// Not in a baseline test: a box that is already checked stays checked, and the key of a selected one clears it (RAM-298, RAM-299).
#[test]
fn boxes_that_are_already_checked_are_not_cleared_and_earlier_answers_stay_typed() {
    let fixture = Fixture::new();
    fixture.put_kitty(1, json!({ "state": "question" }));
    let toppings = question("ASB probe: pick toppings", &["Salt", "Pepper", "Lime"], true);
    let run = |checked: usize| {
        let mut checked = vec![checked];
        answer(&fixture, std::slice::from_ref(&toppings), &[selected(&["Salt"])], |action, last| {
            if action == "send-text" {
                let digit = last.parse().unwrap();
                if checked.contains(&digit) {
                    checked.retain(|number| *number != digit);
                } else {
                    checked.push(digit);
                }
            }
            toppings_form(&toppings, &checked)
        })
    };
    let (result, calls) = run(2);
    assert_eq!((result, keys(&calls).concat()), (KeyOutcome::Done, "send-text -- 1send-key enter".to_owned()));
    let (result, calls) = run(1);
    assert_eq!((result, keys(&calls).concat()), (KeyOutcome::Failed, "send-text -- 1".to_owned()));
    let fruit = question("ASB probe: pick a fruit", &["Kiwi", "Plum"], false);
    let size = question("ASB probe: pick a size", &["Small", "Large"], false);
    let screen = form(1, 2, &fruit) + "\n" + &form(2, 2, &fruit);
    let items = [selected(&["Kiwi"]), selected(&["Large"])];
    let (result, calls) = answer(&fixture, &[fruit, size], &items, |_, _| screen.clone());
    assert_eq!((result, keys(&calls).concat()), (KeyOutcome::Failed, "send-text -- 1".to_owned()));
}

fn command(text: &str) -> Approval {
    approval("Allow a shell command?", &[("Command", text)])
}

fn edit(file: &str) -> Approval {
    approval("Allow a file edit?", &[("File", file)])
}

#[test]
fn match_agy_approval_screen_matches_command_new_file_edit_and_rewritten_commands_with_always_allow_only_on_the_command_screen()
 {
    let command_screen = |shown: &str| {
        format!(
            "Requesting permission for:\n   {shown}\nRun this command?\n> 1. Yes, run command\n  2. Yes, and always allow in this conversation \
             for commands that start with 'touch'\n  3. Yes, and always allow for commands that start with 'touch' (Persist to \
             settings.json)\n  4. No, cancel\n  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command"
        )
    };
    let write = |file: &str| approval("Allow a new file?", &[("File", file), ("Size", "2 characters")]);
    let write_screen = "/home/.../ws/probe2.txt  +1\n  1  +  hi\nAllow creation of this file?\n> 1. Yes, allow creation\n  \
                        2. No, deny creation\n  ↑/↓ Navigate · f full diff";
    let edit_screen = "/home/.../ws/probe2.txt  +1 -1\n  1  -  hi\n  1  +  hello\n  shift+tab to auto-approve file edits\n\
                       Accept this file edit?\n> 1. Yes, accept this change\n  2. No, reject this change\n  ↑/↓ Navigate · f full diff";
    let touch = command_screen("touch asb-probe-ok.txt");
    let ok = command("touch asb-probe-ok.txt");
    let file = "/home/user/ws/probe2.txt";
    for (screen, card, always, digit) in [
        (&*touch, &ok, false, Some('4')),
        (&touch, &ok, true, Some('2')),
        (&command_screen("rtk ls -l"), &command("ls -l"), false, Some('4')),
        (&command_screen("rm -rf /tmp/x"), &ok, false, None),
        (&touch.replace("  4. No, cancel\n", ""), &ok, false, None),
        (write_screen, &write(file), false, Some('2')),
        (write_screen, &write("/home/user/ws/other.txt"), false, None),
        (write_screen, &write(file), true, None),
        (edit_screen, &edit(file), false, Some('2')),
        (edit_screen, &edit(file), true, None),
        (&edit_screen.replace("  2. No, reject this change\n", ""), &edit(file), false, None),
    ] {
        assert_eq!(match_agy_approval_screen(screen, card, always), digit, "{screen}");
    }
}

#[test]
fn watch_agy_approval_and_approve_agy_in_kitty_watch_type_1_or_deny_digit_and_handle_gone_and_stuck_dialogs() {
    let fixture = Fixture::new();
    fixture.put_kitty(1, json!({ "kittyWindowId": "2" }));
    let (touch, file) = (command("touch a.txt"), edit("/home/u/ws/p.txt"));
    let command_screen = "Requesting permission for:\n   touch a.txt\nRun this command?\n> 1. Yes, run command\n  \
                          2. Yes, and always allow\n  3. Yes, persist\n  4. No, cancel\n  ↑/↓ Navigate";
    let edit_screen =
        "/home/.../ws/p.txt  +1 -1\nAccept this file edit?\n> 1. Yes, accept this change\n  2. No, reject this change";
    let shown = |screen: &str| {
        let calls = Calls::default();
        let tools =
            kitty_tools(&fixture.place.home(), &fixture.place.proc, &calls, || Ok(screen.to_owned()), |_, _| Ok(()));
        agy_approval_shown(&fixture.place.records, &id(1), &touch, &tools)
    };
    // The dialog shows and then goes away.
    let mut watch = ApprovalWatch::new(1000);
    assert_eq!(watch.next(shown(command_screen), 1000), WatchStep::Matched);
    assert_eq!(watch.next(shown(command_screen), 60_000), WatchStep::Wait);
    assert_eq!(watch.next(shown("normal prompt\n> "), 61_000), WatchStep::Gone);
    // It never shows: the watch ends after 10 s.
    let mut watch = ApprovalWatch::new(1000);
    let steps = [7000, 10_999, 11_000].map(|now_ms| watch.next(shown("working..."), now_ms));
    assert_eq!(steps, [WatchStep::Wait, WatchStep::Wait, WatchStep::Gone]);

    let approve = |card: &Approval, decision, open: &str, after: &str| {
        let (calls, typed) = (Calls::default(), Mutex::new(false));
        let screen = || Ok(if *typed.lock().unwrap() { after } else { open }.to_owned());
        let key = |_: &[&str], _: Option<&str>| {
            *typed.lock().unwrap() = true;
            Ok(())
        };
        let tools = kitty_tools(&fixture.place.home(), &fixture.place.proc, &calls, screen, key);
        let result = approve_agy_in_kitty(&fixture.place.records, &id(1), card, decision, &tools);
        drop(tools);
        (result, keys(&calls.take()).concat())
    };
    let done = |digit| (KeyOutcome::Done, format!("send-text -- {digit}"));
    assert_eq!(approve(&touch, Decision::Allow, command_screen, "done"), done(1));
    assert_eq!(approve(&touch, Decision::AllowAlways, command_screen, "done"), done(2));
    assert_eq!(approve(&touch, Decision::Deny, command_screen, "User declined"), done(4));
    assert_eq!(approve(&file, Decision::Deny, edit_screen, "User declined"), done(2));
    let gone = approve(&touch, Decision::Allow, "normal prompt", "normal prompt");
    assert_eq!(gone, (KeyOutcome::Closed, String::new()));
    assert_eq!(approve(&touch, Decision::Allow, command_screen, command_screen).0, KeyOutcome::Failed);
}
