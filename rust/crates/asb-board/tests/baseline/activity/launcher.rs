use std::io::{self, PipeReader, Read, Write, pipe};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asb_board::net::launcher::{FIRST_DASHBOARD, FOLLOW_WAIT, LauncherEvent, LauncherHooks, LauncherStart};
use serde_json::{Value, json};

use super::wait_until;

const BASE: &str = "http://127.0.0.1:4629";
const SHORT: Duration = Duration::from_millis(50);

fn token() -> String {
    "ab".repeat(32)
}

fn line(changes: &Value) -> Vec<u8> {
    let mut line = json!({ "url": BASE, "token": token() });
    line.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    format!("{line}\n").into_bytes()
}

fn full_line() -> Vec<u8> {
    line(&json!({ "pid": 4242, "node": "/opt/asb" }))
}

/// A pipe with this data and its end
fn input(data: &[u8]) -> PipeReader {
    let (reader, mut writer) = pipe().unwrap();
    writer.write_all(data).unwrap();
    reader
}

/// The calls of the hooks, and the answers of the follow helper (`None` when the program does not start)
#[derive(Clone, Default)]
struct Calls {
    tokens: Arc<Mutex<Vec<String>>>,
    fetches: Arc<Mutex<Vec<(String, String)>>>,
    follows: Arc<Mutex<Vec<(String, String)>>>,
}

impl Calls {
    fn hooks(&self, answers: &[&'static str]) -> LauncherHooks<&'static str> {
        let calls = self.clone();
        let (tokens, fetches) = (calls.tokens, calls.fetches);
        let answers: Vec<&str> = answers.to_vec();
        LauncherHooks {
            set_token: Box::new(move |token| tokens.lock().unwrap().push(token.into())),
            fetch: Box::new(move |base, route| {
                fetches.lock().unwrap().push((base.into(), route.into()));
                Ok("threads")
            }),
            follow: Box::new(move |program, request| {
                let mut follows = calls.follows.lock().unwrap();
                follows.push((program.into(), request.into()));
                Ok(answers[(follows.len() - 1).min(answers.len() - 1)].into())
            }),
            follow_wait: FOLLOW_WAIT,
        }
    }

    fn follow_count(&self) -> usize {
        self.follows.lock().unwrap().len()
    }
}

/// A start with a full line, after its first request, and what it sends to the application.
fn follow(hooks: LauncherHooks<&'static str>, line: &[u8]) -> (LauncherStart<&'static str>, Receiver<LauncherEvent>) {
    let start = LauncherStart::start(input(line), hooks).unwrap();
    outcome(&start).unwrap();
    let (send, events) = channel();
    start.reconnect(move |event| send.send(event).unwrap());
    (start, events)
}

fn outcome<D: Send + 'static>(start: &LauncherStart<D>) -> Result<D, String> {
    let (send, result) = channel();
    assert!(start.deliver(move |dashboard| send.send(dashboard).unwrap()));
    result.recv_timeout(Duration::from_secs(5)).unwrap()
}

fn wait_follow(start: &LauncherStart<&'static str>, calls: &Calls, count: usize) {
    wait_until(|| calls.follow_count() >= count && !start.is_following());
    assert_eq!(calls.follow_count(), count);
}

fn moved(base: &str, token: &str) -> LauncherEvent {
    LauncherEvent::Moved { base: base.into(), token: token.into() }
}

fn requests(calls: &Calls) -> Vec<Value> {
    let follows = calls.follows.lock().unwrap();
    assert!(follows.iter().all(|(program, request)| program == "/opt/asb" && !request.contains('\n')));
    follows.iter().map(|(_, request)| serde_json::from_str(request).unwrap()).collect()
}

#[test]
fn reconnect_lines_are_delivered_in_order_and_eof_ends_the_reader() {
    let second = line(&json!({ "url": "http://127.0.0.1:4631", "token": "new" }));
    let third = line(&json!({ "url": "http://127.0.0.1:4633/", "token": "third" }));
    let cut = line(&json!({ "url": "http://127.0.0.1:4632", "token": "incomplete" }));
    let data = [&line(&json!({}))[..], b"invalid\n", &[b'x'; 5000], b"\n\xff\n", &second, &third, cut.trim_ascii_end()];
    let calls = Calls::default();
    let start = LauncherStart::start(input(&data.concat()), calls.hooks(&["{}"])).unwrap();
    assert_eq!(start.address().unwrap(), BASE);
    let (send, events) = channel();
    start.reconnect(move |event| send.send(event).unwrap());
    let next = || events.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(next(), moved("http://127.0.0.1:4631", "new"));
    assert_eq!(next(), moved("http://127.0.0.1:4633", "third"));
    std::thread::sleep(SHORT);
    assert!(events.try_recv().is_err());
    // Only the first line sets the token here; the application takes the later ones.
    assert_eq!(*calls.tokens.lock().unwrap(), [token()]);
}

/// Gives one part for each read.
struct Parts(std::vec::IntoIter<Vec<u8>>);

impl Read for Parts {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.next().unwrap_or_default().as_slice().read(buffer)
    }
}

#[test]
fn the_rest_of_a_line_that_is_too_long_is_no_line() {
    let parts = |first: &[Vec<u8>], last: Vec<u8>| {
        let long = [vec![b'x'; 4096], vec![b'x'], line(&json!({ "url": "http://127.0.0.1:4631" })), last];
        Parts([first, &long].concat().into_iter())
    };
    let third = line(&json!({ "url": "http://127.0.0.1:4633", "token": "third" }));
    let start = LauncherStart::start(parts(&[full_line()], third.clone()), Calls::default().hooks(&["{}"])).unwrap();
    let (send, events) = channel();
    start.reconnect(move |event| send.send(event).unwrap());
    assert_eq!(events.recv_timeout(Duration::from_secs(5)).unwrap(), moved("http://127.0.0.1:4633", "third"));
    let start = LauncherStart::start(parts(&[], third), Calls::default().hooks(&["{}"])).unwrap();
    assert!(start.address().is_err());
}

#[test]
fn address_changes_before_the_application_is_ready_wait_in_order() {
    let second = line(&json!({ "url": "http://127.0.0.1:4631", "token": "b" }));
    let (reader, mut writer) = pipe().unwrap();
    writer.write_all(&[full_line(), second].concat()).unwrap();
    let start = LauncherStart::start(reader, Calls::default().hooks(&["{}"])).unwrap();
    outcome(&start).unwrap();
    std::thread::sleep(SHORT);
    let (send, events) = channel();
    start.reconnect(move |event| send.send(event).unwrap());
    assert_eq!(events.try_recv().unwrap(), moved("http://127.0.0.1:4631", "b"));
    writer.write_all(&line(&json!({ "url": "http://127.0.0.1:4632", "token": "c" }))).unwrap();
    assert_eq!(events.recv_timeout(Duration::from_secs(5)).unwrap(), moved("http://127.0.0.1:4632", "c"));
}

#[test]
fn a_lost_stream_runs_the_follow_helper_once_and_a_moved_engine_reconnects_with_its_pid_for_the_next_loss() {
    let calls = Calls::default();
    let answer = r#"{"state":"moved","url":"http://127.0.0.1:4631","token":"new-token","pid":5151}"#;
    let (start, events) = follow(calls.hooks(&[answer]), &full_line());
    start.lost();
    wait_follow(&start, &calls, 1);
    assert_eq!(events.try_recv().unwrap(), moved("http://127.0.0.1:4631", "new-token"));
    start.lost();
    wait_follow(&start, &calls, 2);
    let expected = [json!({ "pid": 4242, "token": token() }), json!({ "pid": 5151, "token": "new-token" })];
    assert_eq!(requests(&calls), expected);
}

#[test]
fn a_quit_from_the_follow_helper_closes_the_board() {
    let calls = Calls::default();
    let (start, events) = follow(calls.hooks(&[r#"{"state":"quit"}"#]), &full_line());
    start.lost();
    wait_follow(&start, &calls, 1);
    assert_eq!(events.try_recv().unwrap(), LauncherEvent::Quit);
    assert!(events.try_recv().is_err());
}

#[test]
fn an_alive_engine_keeps_the_stream_and_the_next_helper_waits_30_seconds() {
    assert_eq!(FOLLOW_WAIT, Duration::from_secs(30));
    let calls = Calls::default();
    let hooks = LauncherHooks { follow_wait: Duration::from_millis(400), ..calls.hooks(&[r#"{"state":"alive"}"#]) };
    let (start, events) = follow(hooks, &full_line());
    start.lost();
    wait_follow(&start, &calls, 1);
    start.lost();
    std::thread::sleep(SHORT);
    assert_eq!(calls.follow_count(), 1);
    std::thread::sleep(Duration::from_millis(400));
    start.lost();
    wait_follow(&start, &calls, 2);
    assert!(events.try_recv().is_err());
}

#[test]
fn after_an_alive_answer_the_next_connected_stream_runs_the_helper_again_and_follows_the_new_engine() {
    // A stopping engine can live on after it closed its streams; the stream then finds the new engine on the same port.
    let calls = Calls::default();
    let answers =
        [r#"{"state":"alive"}"#, r#"{"state":"moved","url":"http://127.0.0.1:4629","token":"new-token","pid":5151}"#];
    let (start, events) = follow(calls.hooks(&answers), &full_line());
    start.connected();
    start.lost();
    wait_follow(&start, &calls, 1);
    assert!(events.try_recv().is_err());
    // A loss in the 30 s wait changes nothing: the recheck still runs at the next connection.
    start.lost();
    start.connected();
    wait_follow(&start, &calls, 2);
    assert_eq!(requests(&calls), [json!({ "pid": 4242, "token": token() }), json!({ "pid": 4242, "token": token() })]);
    assert_eq!(events.try_recv().unwrap(), moved(BASE, "new-token"));
    start.connected();
    std::thread::sleep(SHORT);
    assert_eq!(calls.follow_count(), 2);
}

#[test]
fn a_recheck_with_no_change_runs_no_third_helper() {
    let calls = Calls::default();
    let (start, _events) = follow(calls.hooks(&[r#"{"state":"alive"}"#]), &full_line());
    start.lost();
    wait_follow(&start, &calls, 1);
    for _ in 0..3 {
        start.connected();
        std::thread::sleep(SHORT);
    }
    assert_eq!(calls.follow_count(), 2);
}

/// A follow helper that waits for its answer
fn held_hooks(calls: &Calls) -> (LauncherHooks<&'static str>, Sender<&'static str>) {
    let (answer, answers) = channel::<&'static str>();
    let (answers, follows) = (Mutex::new(answers), calls.follows.clone());
    let follow = move |program: &str, request: &str| {
        follows.lock().unwrap().push((program.into(), request.into()));
        Ok(answers.lock().unwrap().recv().unwrap().into())
    };
    (LauncherHooks { follow: Box::new(follow), ..calls.hooks(&["{}"]) }, answer)
}

#[test]
fn a_connection_while_the_helper_runs_starts_the_recheck_at_once() {
    let calls = Calls::default();
    let (hooks, answer) = held_hooks(&calls);
    let (start, _events) = follow(hooks, &full_line());
    start.lost();
    wait_until(|| calls.follow_count() == 1);
    // One helper runs at a time.
    start.lost();
    start.connected();
    answer.send(r#"{"state":"alive"}"#).unwrap();
    wait_until(|| calls.follow_count() == 2);
    answer.send(r#"{"state":"alive"}"#).unwrap();
    wait_follow(&start, &calls, 2);
}

#[test]
fn a_failed_helper_starts_no_recheck_also_after_a_connection_while_it_ran() {
    let calls = Calls::default();
    let (hooks, answer) = held_hooks(&calls);
    let (start, _events) = follow(hooks, &full_line());
    start.lost();
    wait_until(|| calls.follow_count() == 1);
    start.connected();
    answer.send("not json").unwrap();
    wait_follow(&start, &calls, 1);
    start.connected();
    std::thread::sleep(SHORT);
    assert_eq!(calls.follow_count(), 1);
}

#[test]
fn a_new_loss_drops_the_recheck() {
    let moved = r#"{"state":"moved","url":"http://127.0.0.1:4631","token":"new-token","pid":5151}"#;
    for answer in [moved, r#"{"state":"quit"}"#] {
        let calls = Calls::default();
        let hooks = LauncherHooks { follow_wait: Duration::ZERO, ..calls.hooks(&[r#"{"state":"alive"}"#, answer]) };
        let (start, _events) = follow(hooks, &full_line());
        start.lost();
        wait_follow(&start, &calls, 1);
        start.lost();
        wait_follow(&start, &calls, 2);
        start.connected();
        std::thread::sleep(SHORT);
        assert_eq!(calls.follow_count(), 2, "{answer}");
    }
}

#[cfg(unix)]
#[test]
fn a_helper_failure_writes_one_stderr_line_and_keeps_the_stream() {
    let answers = [
        Ok("".to_owned()),
        Ok(r#"{"state":"moved","url":"http://example.com:1","token":"t","pid":5}"#.into()),
        Ok("{\"state\":\"quit\"}\n{\"state\":\"quit\"}\n".into()),
        Ok(format!("{{\"state\":\"quit\"}}{}", " ".repeat(5000))),
        Err("The follow helper ended with code 1.".to_owned()),
        Err("[Errno 2] No such file or directory: '/opt/asb'".into()),
    ];
    let name = "activity::launcher::a_helper_failure_writes_one_stderr_line_and_keeps_the_stream";
    if let Err(errors) = super::in_own_process(name, &[]) {
        let lines: Vec<&str> = errors.lines().collect();
        assert_eq!(lines.len(), answers.len(), "{errors}");
        assert!(lines.iter().all(|line| line.starts_with("ASB cannot follow its engine: ")), "{errors}");
        assert!(!errors.contains(&token()));
        return;
    }
    for answer in answers {
        let calls = Calls::default();
        let follow_calls = calls.follows.clone();
        let hook = move |program: &str, request: &str| {
            follow_calls.lock().unwrap().push((program.into(), request.into()));
            answer.clone().map(String::into_bytes)
        };
        let (start, events) = follow(LauncherHooks { follow: Box::new(hook), ..calls.hooks(&["{}"]) }, &full_line());
        start.lost();
        wait_follow(&start, &calls, 1);
        // After a failure there is no recheck.
        start.connected();
        std::thread::sleep(SHORT);
        assert_eq!(calls.follow_count(), 1);
        assert!(events.try_recv().is_err());
    }
}

#[test]
fn a_line_of_an_older_launcher_runs_no_follow_helper() {
    let calls = Calls::default();
    for changes in
        [json!({}), json!({ "pid": 4242 }), json!({ "node": "/opt/asb" }), json!({ "pid": 0, "node": "/opt/asb" })]
    {
        let (start, _events) = follow(calls.hooks(&[r#"{"state":"quit"}"#]), &line(&changes));
        start.lost();
        std::thread::sleep(SHORT);
        assert_eq!((calls.follow_count(), start.is_following()), (0, false), "{changes}");
    }
}

#[test]
fn the_address_line_gives_the_local_url_and_the_token_and_starts_the_first_request() {
    let calls = Calls::default();
    let start = LauncherStart::start(input(&line(&json!({}))), calls.hooks(&["{}"])).unwrap();
    assert_eq!(start.address().unwrap(), BASE);
    assert_eq!(*calls.tokens.lock().unwrap(), [token()]);
    assert_eq!(outcome(&start), Ok("threads"));
    // The first request also asks for the engine's saved list; an older engine ignores the query.
    assert_eq!(FIRST_DASHBOARD, "/api/dashboard?stale=1");
    assert_eq!(*calls.fetches.lock().unwrap(), [(BASE.into(), FIRST_DASHBOARD.into())]);
    // The result is for one window and is not kept: a later delivery gets nothing, so that its window asks for itself.
    assert!(!start.deliver(|_| panic!("The result went out.")));
}

/// The `asb` commands of Preferences > AI accounts use it. A launcher without a PID also gives it.
#[test]
fn the_address_line_gives_the_program_of_the_commands() {
    let program = |line: &[u8]| {
        let start = LauncherStart::start(input(line), Calls::default().hooks(&["{}"])).unwrap();
        start.address().unwrap();
        start.program()
    };
    assert_eq!(program(&full_line()).as_deref(), Some("/opt/asb"));
    assert_eq!(program(&line(&json!({ "node": "/opt/asb" }))).as_deref(), Some("/opt/asb"));
    assert_eq!(program(&line(&json!({ "pid": 4242 }))), None);
}

/// A person who starts the board by hand can pipe the line from Windows PowerShell.
#[test]
fn the_address_line_can_have_a_byte_order_mark_or_be_utf_16() {
    let text = String::from_utf8(full_line()).unwrap();
    let utf_16 = |text: &str, to_bytes: fn(u16) -> [u8; 2]| text.encode_utf16().flat_map(to_bytes).collect::<Vec<u8>>();
    let marked = format!("\u{feff}{text}");
    let good = [
        marked.clone().into_bytes(),
        utf_16(&marked, u16::to_le_bytes),
        utf_16(&text, u16::to_le_bytes),
        utf_16(marked.trim_end(), u16::to_be_bytes),
        utf_16(text.trim_end(), u16::to_be_bytes),
    ];
    for data in good {
        let calls = Calls::default();
        let (start, _events) = follow(calls.hooks(&[r#"{"state":"alive"}"#]), &data);
        assert_eq!(start.address().unwrap(), BASE);
        assert_eq!(*calls.tokens.lock().unwrap(), [token()]);
        assert_eq!(*calls.fetches.lock().unwrap(), [(BASE.into(), FIRST_DASHBOARD.into())]);
        start.lost();
        wait_follow(&start, &calls, 1);
        assert_eq!(requests(&calls), [json!({ "pid": 4242, "token": token() })]);
    }
    // The line ends at the byte of the line feed, so half of a big-endian character stays.
    let cut = utf_16(&text, u16::to_be_bytes);
    assert!(LauncherStart::start(input(&cut), Calls::default().hooks(&["{}"])).unwrap().address().is_err());
    let later = [full_line(), format!("\u{feff}{}", text.replace("4629", "4631")).into_bytes()].concat();
    let (_start, events) = follow(Calls::default().hooks(&["{}"]), &later);
    assert_eq!(events.recv_timeout(Duration::from_secs(5)).unwrap(), moved("http://127.0.0.1:4631", &token()));
}

#[test]
fn the_first_result_waits_for_its_window_and_an_error_has_its_text() {
    let (go, wait) = channel::<()>();
    let wait = Mutex::new(wait);
    let calls = Calls::default();
    let fetch = move |_: &str, _: &str| {
        wait.lock().unwrap().recv().unwrap();
        Err("Cannot load sessions. Check that ASB is running, then refresh.".into())
    };
    let hooks = LauncherHooks { fetch: Box::new(fetch), ..calls.hooks(&["{}"]) };
    let start = LauncherStart::start(input(&line(&json!({}))), hooks).unwrap();
    let (send, result) = channel();
    assert!(start.deliver(move |dashboard| send.send(dashboard).unwrap()));
    assert!(!start.deliver(|_| {}));
    assert!(result.recv_timeout(SHORT).is_err());
    go.send(()).unwrap();
    let error = result.recv_timeout(Duration::from_secs(5)).unwrap().unwrap_err();
    assert_eq!(error, "Cannot load sessions. Check that ASB is running, then refresh.");
    // An error of the program itself
    let hooks = LauncherHooks { fetch: Box::new(|_, _| panic!("made up")), ..calls.hooks(&["{}"]) };
    let start = LauncherStart::start(input(&line(&json!({}))), hooks).unwrap();
    assert_eq!(outcome(&start), Err("Cannot load sessions.".into()));
}

#[test]
fn a_line_that_is_not_an_address_stops_the_start_and_sends_no_request() {
    const NO_ADDRESS: &str = "ASB did not get the engine address from its launcher.";
    const NOT_LOCAL: &str = "Use the local ASB address: http://127.0.0.1:<port>.";
    let url = |url: &str| line(&json!({ "url": url }));
    let cases: [(&[u8], &str); 16] = [
        (b"", NO_ADDRESS),
        (b"\n", NO_ADDRESS),
        (b"not json\n", NO_ADDRESS),
        (b"[]\n", NO_ADDRESS),
        (b"{\"url\": 4, \"token\": \"t\"}\n", NO_ADDRESS),
        (b"{\"url\": \"http://127.0.0.1:4629\"}\n", NO_ADDRESS),
        (b"{\"token\": \"t\"}\n", NO_ADDRESS),
        (b"{\"url\": \"http://127.0.0.1:4629\", \"token\": 5}\n", NO_ADDRESS),
        (&[b'x'; 5000], NO_ADDRESS),
        (&url("http://example.com:4629"), NOT_LOCAL),
        (&url("http://127.0.0.1:4629/path"), NOT_LOCAL),
        (&url("https://127.0.0.1:4629"), NOT_LOCAL),
        (&url("http://127.0.0.1:0"), NOT_LOCAL),
        (&url(""), NOT_LOCAL),
        (&url("http://127.0.0.1:65536"), "Port out of range 0-65535"),
        (&url("http://127.0.0.1:x"), "Port could not be cast to integer value as 'x'"),
    ];
    for (data, problem) in cases {
        let calls = Calls::default();
        let start = LauncherStart::start(input(data), calls.hooks(&["{}"])).unwrap();
        assert_eq!(start.address().unwrap_err(), problem, "{}", String::from_utf8_lossy(data));
        std::thread::sleep(Duration::from_millis(5));
        assert!(calls.tokens.lock().unwrap().is_empty() && calls.fetches.lock().unwrap().is_empty());
    }
}

#[test]
fn the_first_line_can_end_with_the_input_and_has_at_most_4096_bytes() {
    let long = |size: usize| {
        let empty = line(&json!({ "more": "" })).len() - 1;
        line(&json!({ "more": "x".repeat(size - empty) }))
    };
    let address = |data: &[u8]| LauncherStart::start(input(data), Calls::default().hooks(&["{}"])).unwrap().address();
    assert_eq!(address(line(&json!({})).trim_ascii_end()).unwrap(), BASE);
    assert_eq!(address(&long(4096)).unwrap(), BASE);
    assert_eq!(address(long(4096).trim_ascii_end()).unwrap(), BASE);
    assert!(address(&long(4097)).is_err());
    assert!(address(long(4097).trim_ascii_end()).is_err());
}

/// The baseline has the same end: the thread of the helper stops before it takes the answer, so no other helper runs.
#[cfg(target_os = "linux")]
#[test]
fn a_stderr_that_cannot_be_written_ends_the_follow_with_no_panic() {
    let test = "activity::launcher::a_stderr_that_cannot_be_written_ends_the_follow_with_no_panic";
    if let Some(mut command) = super::own_process(test) {
        let full = std::fs::File::options().write(true).open("/dev/full").unwrap();
        let output = command.stderr(full).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && text.contains("1 passed"), "{:?} {text}", output.status);
        return;
    }
    std::panic::set_hook(Box::new(|_| std::process::abort()));
    let calls = Calls::default();
    let (start, events) = follow(calls.hooks(&["not json"]), &full_line());
    start.lost();
    wait_until(|| calls.follow_count() == 1);
    std::thread::sleep(SHORT);
    assert!(start.is_following());
    start.lost();
    std::thread::sleep(SHORT);
    assert_eq!(calls.follow_count(), 1);
    assert!(events.try_recv().is_err());
}
