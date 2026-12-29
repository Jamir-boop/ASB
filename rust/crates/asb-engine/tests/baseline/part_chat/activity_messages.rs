//! `test/activity-messages.test.mjs`: the caches, the member replies, and the services. The records and the merge are in the tests of `asb-core`.

use std::cell::{Cell, RefCell};
use std::fs;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use asb_core::activity::claude_messages::{ClaudeMessage, ClaudeMessages, ClaudeMessagesOptions};
use asb_core::activity::messages::{
    ActivityRecord, Body, LocalMessages, Machine, MemberActivity, MessageBoard, SeatRow, THREAD_SIZE, ThreadFilter,
    TranscriptMessages,
};
use asb_core::activity::{ActivitySource, Direction, MessageStatus};
use asb_core::js;
use asb_core::reader::LoadError;
use asb_core::sqlite::Row;
use asb_core::usage::buckets::Period;
use asb_engine::activity::{ActivityMessages, ActivityServices, Loading};
use serde_json::{Value, json};

const X: &str = "00000000-0000-4000-8000-000000000001";
const Y: &str = "00000000-0000-4000-8000-000000000002";
const MESSAGE: &str = "10000000-0000-4000-8000-000000000730";
/// 2026-10-20T12:30:00Z
const NOW_MS: i64 = 1_792_499_400_000;

fn ready<T: 'static>(value: Result<T, LoadError>) -> Loading<T> {
    Box::pin(std::future::ready(value))
}

/// The calls that a read makes.
#[derive(Default)]
struct Calls {
    queries: AtomicUsize,
    records: AtomicUsize,
    texts: AtomicUsize,
}

impl Calls {
    fn now(&self) -> [usize; 3] {
        [&self.queries, &self.records, &self.texts].map(|count| count.load(Ordering::Relaxed))
    }
}

struct CountedReader {
    reader: ClaudeMessages,
    calls: Arc<Calls>,
}

impl TranscriptMessages for CountedReader {
    fn records(&self, sources: &[ActivitySource], since_ms: f64) -> Vec<ClaudeMessage> {
        self.calls.records.fetch_add(1, Ordering::Relaxed);
        self.reader.records(sources, since_ms)
    }

    fn text(&self, message: &ClaudeMessage) -> Option<String> {
        self.calls.texts.fetch_add(1, Ordering::Relaxed);
        self.reader.text(message)
    }
}

/// One message in a Bridge database of X and one in its transcript, and what the services say.
struct Fixture {
    _folder: tempfile::TempDir,
    services: ActivityServices,
    calls: Arc<Calls>,
    clock: Arc<AtomicI64>,
    changes: Rc<Cell<u64>>,
    busy: Rc<Cell<bool>>,
}

/// The rows of the made-up Bridge database, whose message has this time in seconds.
fn query(sql: &str, created_at: f64) -> Vec<Row> {
    let row = |value: Value| Row(value.as_object().unwrap().clone());
    let columns = ["id", "peer_id", "direction", "status", "text", "created_at", "kind"];
    if sql.starts_with("pragma") {
        return columns.map(|name| row(json!({ "name": name }))).into();
    }
    vec![row(
        json!({ "id": MESSAGE, "peer_id": Y, "direction": "out", "status": "delivered", "text": "Kept bridge body.",
        "status_reason": "", "created_at": created_at }),
    )]
}

fn fixture() -> Fixture {
    fixture_at(((NOW_MS - 60_000) / 1000) as f64)
}

fn fixture_at(created_at: f64) -> Fixture {
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().to_str().unwrap().to_owned();
    let (bridge, project) = (format!("{home}/codex/plugin-state/asb-bridge"), format!("{home}/projects/p"));
    fs::create_dir_all(&bridge).unwrap();
    fs::create_dir_all(&project).unwrap();
    let database = format!("{bridge}/{X}.sqlite");
    fs::write(&database, "").unwrap();
    let call = json!([{ "type": "tool_use", "name": "SendMessage", "id": "cached-send",
        "input": { "to": "beta-helper", "message": "Kept transcript body." } }]);
    let event = json!({ "type": "assistant", "sessionId": X, "timestamp": "2026-10-20T12:29:00.000Z",
        "message": { "content": call } });
    let transcript = format!("{project}/{X}.jsonl");
    fs::write(&transcript, js::stringify(&event) + "\n").unwrap();
    for file in [database, transcript] {
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_millis(NOW_MS as u64);
        fs::OpenOptions::new().write(true).open(file).unwrap().set_modified(time).unwrap();
    }

    let (calls, clock) = (Arc::<Calls>::default(), Arc::new(AtomicI64::new(NOW_MS)));
    let own_clock = clock.clone();
    let options = ClaudeMessagesOptions {
        now: Box::new(move || own_clock.load(Ordering::Relaxed)),
        ..ClaudeMessagesOptions::new(&*home, "")
    };
    let reader = CountedReader { reader: ClaudeMessages::new(options), calls: calls.clone() };
    let own_calls = calls.clone();
    let local = LocalMessages::with_query(
        format!("{home}/none"),
        Some(Box::new(reader)),
        Box::new(move |_, sql| {
            own_calls.queries.fetch_add(1, Ordering::Relaxed);
            Ok(query(sql, created_at))
        }),
    );
    let sources = vec![
        ActivitySource {
            enabled: true,
            provider: "codex".into(),
            data_dir: format!("{home}/codex"),
            ..Default::default()
        },
        ActivitySource {
            enabled: true,
            provider: "claude-desktop-code".into(),
            data_dir: format!("{home}/claude"),
            projects_dir: format!("{home}/projects"),
        },
    ];
    let row = |id: &str| {
        (id.to_owned(), SeatRow { title: format!("Task {id}"), provider: "codex".into(), remote_machine_id: None })
    };
    let board = MessageBoard {
        rows: [row(X), row(Y)].into(),
        row_keys: [X, Y].map(|id| (id.to_owned(), id.to_owned())).into(),
    };
    let mut services = ActivityServices::new(
        Arc::new(local),
        Box::new(move || ready(Ok(sources.clone()))),
        Box::new(move || ready(Ok(board.clone()))),
        Box::new(|| Machine { machine_id: "a".repeat(16), name: "engine-a".into() }),
    );
    let (changes, busy) = (Rc::<Cell<u64>>::default(), Rc::<Cell<bool>>::default());
    let (own_clock, own_changes, own_busy) = (clock.clone(), changes.clone(), busy.clone());
    services.now = Box::new(move || own_clock.load(Ordering::Relaxed));
    services.changes = Some(Box::new(move || own_changes.get()));
    services.busy = Box::new(move || own_busy.get());
    Fixture { _folder: folder, services, calls, clock, changes, busy }
}

fn run<T>(future: impl Future<Output = T>) -> T {
    asb_engine::runtime().unwrap().block_on(future)
}

/// A report and a member reply, as the board and a group member ask for them.
async fn both(activity: &ActivityMessages, period: Period) -> [Value; 2] {
    [activity.report(period, true).await.unwrap(), activity.member_reply(period).await.unwrap()]
}

/// Each count is larger.
#[track_caller]
fn assert_new_read(calls: &Calls, before: [usize; 3]) {
    let now = calls.now();
    assert!(now.iter().zip(before).all(|(now, before)| *now > before), "{before:?} {now:?}");
}

fn texts(reply: &Value) -> Vec<&str> {
    let mut texts: Vec<&str> =
        reply["messages"].as_array().unwrap().iter().map(|item| item["text"].as_str().unwrap()).collect();
    texts.sort_unstable();
    texts
}

#[test]
fn unchanged_idle_reports_and_member_replies_reuse_records_and_texts_for_five_minutes() {
    let Fixture { services, calls, clock, changes, _folder, .. } = fixture();
    let activity = ActivityMessages::new(services);
    run(async {
        let [_, first] = both(&activity, Period::Hours24).await;
        assert_eq!(texts(&first), ["Kept bridge body.", "Kept transcript body."]);
        let before = calls.now();
        assert!(before.iter().all(|count| *count > 0), "{before:?}");
        clock.fetch_add(30_000, Ordering::Relaxed);
        assert_eq!(both(&activity, Period::Hours24).await[1]["messages"], first["messages"]);
        clock.fetch_add(5 * 60_000 - 30_001, Ordering::Relaxed);
        both(&activity, Period::Hours24).await;
        assert_eq!(calls.now(), before);
        changes.set(1);
        both(&activity, Period::Hours24).await;
        assert_new_read(&calls, before);
        let before = calls.now();
        clock.fetch_add(5 * 60_000, Ordering::Relaxed);
        both(&activity, Period::Hours24).await;
        assert_new_read(&calls, before);
    });
}

/// A time in seconds that JavaScript holds, and in milliseconds it does not.
#[test]
fn a_kept_member_reply_has_its_message_with_an_infinite_time() {
    let Fixture { services, calls, _folder, .. } = fixture_at(1e306);
    let activity = ActivityMessages::new(services);
    run(async {
        let first = activity.member_reply(Period::Hours24).await.unwrap();
        assert_eq!(texts(&first), ["Kept bridge body.", "Kept transcript body."]);
        let before = calls.now();
        assert_eq!(activity.member_reply(Period::Hours24).await.unwrap(), first);
        assert_eq!(calls.now(), before);
    });
}

#[test]
fn busy_message_reads_reuse_records_only_within_ten_seconds_even_after_a_local_change() {
    let Fixture { services, calls, clock, changes, busy, _folder } = fixture();
    let activity = ActivityMessages::new(services);
    busy.set(true);
    run(async {
        both(&activity, Period::Hours24).await;
        let first = calls.now();
        clock.fetch_add(9_999, Ordering::Relaxed);
        changes.set(1);
        both(&activity, Period::Hours24).await;
        assert_eq!(calls.now(), first);
        clock.fetch_add(1, Ordering::Relaxed);
        both(&activity, Period::Hours24).await;
        assert_new_read(&calls, first);
    });
}

#[test]
fn a_longer_messages_period_reads_again_and_a_cached_claude_record_still_gives_its_thread_text() {
    let Fixture { services, calls, clock, _folder, .. } = fixture();
    let activity = ActivityMessages::new(services);
    run(async {
        both(&activity, Period::Hours24).await;
        let first = calls.now();
        clock.fetch_add(30_000, Ordering::Relaxed);
        both(&activity, Period::Days7).await;
        assert_new_read(&calls, first);
        let records = calls.now()[1];
        let filter = ThreadFilter::Seat(X.into());
        let thread = activity.thread(Period::Days7, filter, THREAD_SIZE).await.unwrap().unwrap();
        assert_eq!(calls.now()[1], records);
        assert_eq!(texts(&thread), ["Kept bridge body.", "Kept transcript body."]);
        // A shorter period takes the records of the longer one, without the older messages.
        both(&activity, Period::Hours24).await;
        assert_eq!(calls.now()[1], records);
        let span = Some((0.0, NOW_MS as f64));
        assert_eq!(activity.thread(Period::Days7, ThreadFilter::All(span), 1).await.unwrap(), None);
    });
}

#[test]
fn without_a_change_counter_every_messages_request_still_reads_local_records_and_member_texts() {
    let Fixture { mut services, calls, _folder, .. } = fixture();
    services.changes = None;
    let activity = ActivityMessages::new(services);
    run(async {
        both(&activity, Period::Hours24).await;
        let first = calls.now();
        both(&activity, Period::Hours24).await;
        assert_new_read(&calls, first);
        assert!(calls.now()[1] >= first[1] + 2);
    });
}

/// The two tests for the reports with no body (`text: false`, and with labels).
#[test]
fn a_report_reads_no_body_and_without_labels_it_has_none() {
    let Fixture { services, calls, _folder, .. } = fixture();
    let activity = ActivityMessages::new(services);
    let keys = |report: &Value| -> Vec<String> {
        let messages = report["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        messages[0].as_object().unwrap().keys().cloned().collect()
    };
    let plain = ["id", "from", "to", "atMs", "status", "reason", "local"];
    run(async {
        let report = activity.report(Period::Days7, false).await.unwrap();
        assert_eq!(keys(&report), plain);
        let report = activity.report(Period::Days7, true).await.unwrap();
        assert_eq!(keys(&report), [&plain[..], &["fromLabel", "toLabel"]].concat());
        assert!(!js::stringify(&report).contains("body."));
        // The columns and the rows of one database, and no text.
        assert_eq!(calls.now(), [2, 1, 0]);
    });
}

/// The usage part of the group merge test.
#[test]
fn a_member_reply_has_the_local_records_and_the_hourly_usage() {
    let Fixture { mut services, _folder, .. } = fixture();
    let no_scan = json!({ "complete": true, "files": 0, "scannedFiles": 0 });
    let hourly = Rc::new(RefCell::new(json!({ "usage": [{ "app": "codex" }], "sessions": [{ "id": "s-1" }],
        "scan": { "complete": false, "files": 9, "scannedFiles": 3 } })));
    let own_hourly = hourly.clone();
    services.local_hourly = Some(Box::new(move |_| ready(Ok(own_hourly.borrow().clone()))));
    let activity = ActivityMessages::new(services);
    run(async {
        let reply = activity.member_reply(Period::Days90).await.unwrap();
        assert_eq!(reply["messages"], Value::Array(activity.local_records(Period::Days90).await.unwrap()));
        assert_eq!(reply["messages"].as_array().unwrap().len(), 2);
        let wanted = r#"{"messages":[],"usage":[{"app":"codex"}],"sessions":[{"id":"s-1"}],"scan":{"complete":false,"files":9,"scannedFiles":3}}"#;
        assert_eq!(js::stringify(&activity.member_reply(Period::All).await.unwrap()), wanted);
        for odd in [json!({ "usage": {}, "sessions": null }), Value::Null] {
            hourly.replace(odd);
            let reply = activity.member_reply(Period::All).await.unwrap();
            assert_eq!(reply, json!({ "messages": [], "usage": [], "scan": no_scan }));
        }
    });
    let activity = ActivityMessages::new(fixture().services);
    let reply = run(activity.member_reply(Period::All)).unwrap();
    assert_eq!(reply, json!({ "messages": [], "usage": [], "scan": no_scan }));
}

#[test]
fn a_group_that_fails_counts_as_no_members_and_each_other_error_fails_the_report() {
    let member = || MemberActivity {
        machine_id: "b".repeat(16),
        name: "engine-b".into(),
        state: "offline".into(),
        last_report_at_ms: NOW_MS as f64,
        messages: vec![ActivityRecord {
            id: "m-1".into(),
            from: "x".into(),
            to: X.into(),
            at_ms: (NOW_MS - 1000) as f64,
            status: MessageStatus::Held,
            reason: "",
            direction: Direction::Out,
            label: String::new(),
            body: Body::default(),
        }],
    };
    let Fixture { mut services, _folder, .. } = fixture();
    services.group = Some(Box::new(move |period| {
        ready(if period == Period::Days7 { Ok(vec![member()]) } else { Err(LoadError::new("No group.")) })
    }));
    let activity = ActivityMessages::new(services);
    run(async {
        let counts = async |period| {
            let report = activity.report(period, true).await.unwrap();
            ["machines", "messages"].map(|key| report[key].as_array().unwrap().len())
        };
        assert_eq!(counts(Period::Days7).await, [2, 3]);
        assert_eq!(counts(Period::Days30).await, [1, 2]);
    });

    let Fixture { mut services, _folder, .. } = fixture();
    services.dashboard = Box::new(|| ready(Err(LoadError::new("No board."))));
    let error = run(ActivityMessages::new(services).report(Period::Days7, true)).unwrap_err();
    assert_eq!(error.message, "No board.");
    let Fixture { mut services, _folder, .. } = fixture();
    services.sources = Box::new(|| ready(Err(LoadError::new("No sources."))));
    let activity = ActivityMessages::new(services);
    assert_eq!(run(activity.report(Period::Days7, true)).unwrap_err().message, "No sources.");
    assert_eq!(run(activity.member_reply(Period::Days7)).unwrap_err().message, "No sources.");
}

/// The reader stops here until the test lets it go on.
struct SlowReader {
    started: mpsc::Sender<()>,
    go_on: std::sync::Mutex<mpsc::Receiver<()>>,
    ended: Arc<AtomicBool>,
}

impl TranscriptMessages for SlowReader {
    fn records(&self, _: &[ActivitySource], _: f64) -> Vec<ClaudeMessage> {
        self.started.send(()).unwrap();
        self.go_on.lock().unwrap().recv().unwrap();
        self.ended.store(true, Ordering::Relaxed);
        Vec::new()
    }

    fn text(&self, _: &ClaudeMessage) -> Option<String> {
        None
    }
}

/// No baseline test: a request that goes away does not stop a read of JavaScript.
#[test]
fn a_read_goes_on_when_its_request_goes_away() {
    let (started, has_started) = mpsc::channel();
    let (let_go, go_on) = mpsc::channel();
    let ended = Arc::<AtomicBool>::default();
    let reader = SlowReader { started, go_on: go_on.into(), ended: ended.clone() };
    let Fixture { mut services, _folder, .. } = fixture();
    services.local = Arc::new(LocalMessages::new("/made-up/none", Some(Box::new(reader))));
    let activity = ActivityMessages::new(services);
    let runtime = asb_engine::runtime().unwrap();
    runtime.block_on(async {
        tokio::select! {
            biased;
            _ = activity.report(Period::Days7, true) => panic!("The reader waits."),
            _ = tokio::task::spawn_blocking(move || has_started.recv().unwrap()) => {}
        }
    });
    assert!(!ended.load(Ordering::Relaxed));
    let_go.send(()).unwrap();
    // The end of the runtime waits for its threads.
    drop(runtime);
    assert!(ended.load(Ordering::Relaxed));
}
