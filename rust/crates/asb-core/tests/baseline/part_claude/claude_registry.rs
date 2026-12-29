//! `test/claude-registry.test.mjs`. "a registry record that grows after its stat is refused" is in `src/claude/registry.rs`.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::sync::{Arc, Mutex};

use asb_core::claude::approvals::{AppApprovals, ApprovalLogs};
use asb_core::claude::registry::{ClaudeRegistry, LiveRecord, RegistryIo, live_processes_changed};
use asb_core::reader::{FileScan, WatchState};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::fixture::{NOW, live_record, local_time, ms, with};
use crate::support::at;

// The Windows registry rules, asked for with `windows`: synthetic records and a given `is_alive`, on any system.
const SESSION: &str = "11111111-1111-4111-8111-111111111111";

fn pipe(digits: &str) -> String {
    format!(r"\\.\pipe\LOCAL\cc-msg-{}", digits.repeat(16))
}

/// The name in a list of the pipes.
fn pipe_name(address: &str) -> String {
    address[9..].to_owned()
}

fn record(pid: u32, fields: Value) -> String {
    let record = json!({
        "pid": pid, "sessionId": SESSION, "name": "synthetic", "procStart": "133000000000000000", "peerProtocol": 1,
        "entrypoint": "cli",
    });
    with(record, fields).to_string()
}

#[test]
fn the_process_only_check_detects_a_dead_or_reused_linux_pid_and_a_removed_windows_pipe() {
    let record =
        LiveRecord { pid: 101, proc_start: "123".into(), messaging_socket_path: Some(pipe("ab")), ..live_record() };
    let records = [record];
    let system = RegistryIo::system();
    for (start, wanted) in [(Some("123"), false), (None, true), (Some("124"), true)] {
        let io = RegistryIo { process_start: &|_| start.map(str::to_owned), ..system };
        assert_eq!(live_processes_changed(&records, false, &io), wanted, "{start:?}");
    }
    let listed = || Ok(vec![pipe_name(&pipe("ab"))]);
    let windows = RegistryIo { is_alive: &|pid| pid == 101, list_pipes: &listed, ..system };
    assert!(!live_processes_changed(&records, true, &windows));
    assert!(live_processes_changed(&records, true, &RegistryIo { list_pipes: &|| Ok(vec![]), ..windows }));
    assert!(live_processes_changed(&records, true, &RegistryIo { is_alive: &|_| false, ..windows }));
    let unavailable = || Err(io::ErrorKind::Other.into());
    assert!(!live_processes_changed(&records, true, &RegistryIo { list_pipes: &unavailable, ..windows }));
}

/// The baseline test also checks the size of the read buffers; `src/claude/registry.rs` has the test of the limit.
#[test]
fn the_windows_rules_keep_a_live_pipe_record_with_its_recorded_start_and_drop_everything_else() {
    let folder = TempDir::new().unwrap();
    let address = pipe("ab");
    let write = |pid: u32, fields: Value| {
        let fields = with(json!({ "messagingSocketPath": address }), fields);
        fs::write(at(&folder, &format!("{pid}.json")), record(pid, fields)).unwrap();
    };
    write(101, json!({}));
    write(102, json!({ "messagingSocketPath": "/synthetic/s/102.sock" }));
    write(103, json!({ "peerProtocol": 2 }));
    write(200, json!({}));
    write(104, json!({ "procStart": 133_000_000_000_000_000_i64 }));
    write(105, json!({ "procStart": "13300000000000000x" }));
    write(106, json!({ "procStart": "1".repeat(21) }));
    let long = format!("{}{}", record(107, json!({ "procStart": "1" })), " ".repeat(256 * 1024));
    fs::write(at(&folder, "107.json"), long).unwrap();
    fs::create_dir(at(&folder, "108.json")).unwrap();
    // A link to a valid record outside the folder. Symbolic links need extra rights on Windows.
    #[cfg(unix)]
    {
        fs::create_dir(at(&folder, "outside")).unwrap();
        fs::write(at(&folder, "outside/109.json"), record(109, json!({ "procStart": "1" }))).unwrap();
        std::os::unix::fs::symlink(at(&folder, "outside/109.json"), at(&folder, "109.json")).unwrap();
    }
    let listed = || Ok(vec![pipe_name(&address)]);
    let is_alive = |pid| (101..=109).contains(&pid);
    let io = RegistryIo { is_alive: &is_alive, list_pipes: &listed, ..RegistryIo::system() };
    let records = ClaudeRegistry::default().read_live(&[&at(&folder, "")], true, &io).unwrap();
    let start = "133000000000000000";
    let found: Vec<_> = records
        .iter()
        .map(|record| (record.pid, record.proc_start.as_str(), record.messaging_socket_path.as_deref()))
        .collect();
    assert_eq!(found, [(101, start, Some(address.as_str())), (102, start, None), (103, start, None)]);
}

#[test]
fn on_windows_a_record_with_a_message_pipe_counts_only_while_its_pipe_is_listed_and_a_list_failure_keeps_the_pid_rule()
{
    let folder = TempDir::new().unwrap();
    for (pid, fields) in [
        (301, json!({ "messagingSocketPath": pipe("cd") })),
        (302, json!({ "messagingSocketPath": pipe("ef") })),
        (303, json!({})),
    ] {
        fs::write(at(&folder, &format!("{pid}.json")), record(pid, fields)).unwrap();
    }
    let pids = |list_pipes: &dyn Fn() -> io::Result<Vec<String>>| -> Vec<u32> {
        let io = RegistryIo { is_alive: &|_| true, list_pipes, ..RegistryIo::system() };
        let records = ClaudeRegistry::default().read_live(&[&at(&folder, "")], true, &io).unwrap();
        records.iter().map(|record| record.pid).collect()
    };
    // The names come without `\\.\pipe\`, in other letter case than the record.
    let names = || Ok(vec!["other".to_owned(), format!(r"local\CC-MSG-{}", "CD".repeat(16))]);
    assert_eq!(pids(&names), [301, 303]);
    assert_eq!(pids(&|| Err(io::ErrorKind::PermissionDenied.into())), [301, 302, 303]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_registry_record_with_the_same_file_stat_is_parsed_once_and_its_process_check_runs_at_each_read() {
    use super::fixture::{Fixture, Opens, Peer, set_file_time};
    let fixture = Fixture::new();
    let mut peer = Peer::new();
    peer.write(&fixture, json!({ "name": "made-up-a" }));
    let folder = fixture.path("sessions");
    let opens = Opens::of(&folder);
    let registry = ClaudeRegistry::default();
    // A record that changed in the last 2 s is read again (coarse file times).
    let later = || asb_core::js::now_ms() as f64 + 2_100.0;
    let io = RegistryIo { now_ms: &later, ..RegistryIo::system() };
    let names = || -> Vec<String> {
        registry
            .read_live(&[&folder], false, &io)
            .unwrap()
            .into_iter()
            .map(|record| record.name.to_string_lossy())
            .collect()
    };
    assert_eq!(names(), ["made-up-a"]);
    assert_eq!(names(), ["made-up-a"]);
    assert_eq!(opens.count(), 1);
    peer.write(&fixture, json!({ "name": "made-up-b" }));
    // Make the same-size rewrite visible even on a coarse clock.
    set_file_time(&fixture.path(&peer.file()), 1000.0);
    opens.take();
    assert_eq!(names(), ["made-up-b"]);
    assert_eq!(opens.count(), 1);
    // The process ends with no change of its record file.
    peer.end();
    assert!(names().is_empty());
}

/// RCL-330: without the Windows rules, only Linux has live records. The start time is right here, so the system is the only reason.
#[cfg(target_os = "macos")]
#[test]
fn on_a_mac_the_registry_has_no_live_record() {
    let folder = TempDir::new().unwrap();
    let pid = std::process::id();
    fs::write(at(&folder, &format!("{pid}.json")), record(pid, json!({}))).unwrap();
    let io = RegistryIo { process_start: &|_| Some("133000000000000000".to_owned()), ..RegistryIo::system() };
    assert!(ClaudeRegistry::default().read_live(&[&at(&folder, "")], false, &io).unwrap().is_empty());
}

const APP_SESSION: &str = "local_aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const OTHER_APP_SESSION: &str = "local_bbbbbbbb-cccc-4ddd-8eee-ffffffffffff";
const REQUEST: &str = "11111111-2222-4333-8444-555555555555";
const OTHER_REQUEST: &str = "22222222-3333-4444-8555-666666666666";
const CLICK: &str = "browser:left_click";

fn log_line(text: &str) -> String {
    format!("{} [info] {text}\n", local_time(NOW))
}

fn approval_line(id: &str, session: &str, tool: &str) -> String {
    log_line(&format!("Emitted tool permission request {id} for {tool} in session {session}"))
}

fn first_approval() -> String {
    approval_line(REQUEST, APP_SESSION, CLICK)
}

fn received(id: &str) -> String {
    log_line(&format!("Received permission response for {id}: once (tool: {CLICK})"))
}

/// The log of an app folder and one reader.
struct AppLog {
    folder: TempDir,
    logs: ApprovalLogs,
}

impl AppLog {
    fn new(text: &str) -> Self {
        let folder = TempDir::new().unwrap();
        fs::create_dir(at(&folder, "logs")).unwrap();
        let log = Self { folder, logs: ApprovalLogs::default() };
        log.write(text);
        log
    }

    fn file(&self) -> String {
        at(&self.folder, "logs/main.log")
    }

    fn write(&self, text: &str) {
        fs::write(self.file(), text).unwrap();
    }

    fn append(&self, text: &str) {
        io::Write::write_all(&mut fs::File::options().append(true).open(self.file()).unwrap(), text.as_bytes())
            .unwrap();
    }

    fn read(&self) -> AppApprovals {
        self.logs.read(self.folder.path().to_str().unwrap(), false, &FileScan::untrusted())
    }

    /// Each session with the tool and the time of its approval.
    fn approvals(&self) -> Vec<(String, String, f64)> {
        let approvals = self.read().by_session;
        approvals.into_iter().map(|(session, approval)| (session, approval.tool, approval.at_ms)).collect()
    }

    fn count(&self) -> usize {
        self.read().by_session.len()
    }

    fn sessions(&self) -> Vec<String> {
        self.read().by_session.into_keys().collect()
    }
}

fn approval(session: &str, tool: &str, at_ms: f64) -> (String, String, f64) {
    (session.to_owned(), tool.to_owned(), at_ms)
}

#[test]
fn app_approvals_return_only_the_tool_and_local_time_of_the_newest_open_request_per_session() {
    let later = approval_line(OTHER_REQUEST, APP_SESSION, "Read").replace(&local_time(NOW), &local_time(ms(1000)));
    let log = AppLog::new(&(first_approval() + &later));
    assert_eq!(log.approvals(), [approval(APP_SESSION, "Read", ms(1000))]);
    log.append(&log_line(&format!("Received permission response for {OTHER_REQUEST}: once (tool: Read)")));
    assert_eq!(log.approvals(), [approval(APP_SESSION, CLICK, NOW)]);
    assert_eq!(log.approvals(), [approval(APP_SESSION, CLICK, NOW)]);
}

#[test]
fn both_app_response_forms_close_requests_for_known_and_unknown_decisions() {
    for decision in ["once", "always", "deny", "cancelled"] {
        for response in [
            format!("Received permission response for {REQUEST}: {decision} (tool: {CLICK})"),
            format!(
                "LocalSessions.respondToToolPermission: requestId={REQUEST}, decision={decision}, hasUpdatedInput=true"
            ),
        ] {
            let log = AppLog::new(&first_approval());
            assert_eq!(log.count(), 1);
            log.append(&log_line(&response));
            assert_eq!(log.count(), 0, "{response}");
        }
    }
}

#[test]
fn a_finished_app_quit_closes_all_approvals_only_at_will_quit_and_crlf_line_ends_work() {
    let crlf = |text: &str| text.replace('\n', "\r\n");
    let log = AppLog::new(&crlf(&(first_approval() + &approval_line(OTHER_REQUEST, OTHER_APP_SESSION, "Bash"))));
    assert_eq!(log.count(), 2);
    for text in [
        "beforeQuit: handler fired, going down",
        "beforeQuit: handler is not yet run, preventing quit and cleaning things up",
        "Successully ran all onQuitCleanup handlers, marking readyForQuit",
        "beforeQuit: handler fired, going down",
        "beforeQuit: handler is ready for quit, so quitting",
    ] {
        log.append(&crlf(&log_line(text)));
        assert_eq!(log.count(), 2, "{text}");
    }
    log.append(&crlf(&log_line("willQuit: handler fired, going down")));
    assert_eq!(log.count(), 0);
    log.append(&log_line("willQuit: handler is ready for quit, so quitting"));
    assert_eq!(log.count(), 0);
}

#[test]
fn a_vetoed_quit_and_a_second_app_launch_keep_the_approvals_open() {
    let log = AppLog::new(&first_approval());
    for text in [
        "beforeQuit: handler fired, going down",
        "beforeQuit: vetoed by before-quit interceptor",
        "Not main instance, returning early from app ready",
        "Quit requested before 'ready'; not creating the main window",
    ] {
        log.append(&log_line(text));
        assert_eq!(log.count(), 1, "{text}");
    }
}

#[test]
fn an_aborted_app_approval_closes_its_request_only() {
    let log = AppLog::new(&(first_approval() + &approval_line(OTHER_REQUEST, OTHER_APP_SESSION, "Bash")));
    log.append(&log_line(&format!("Permission request {OTHER_REQUEST} for Bash aborted")));
    assert_eq!(log.sessions(), [APP_SESSION]);
    log.append(&log_line(&format!("Permission request {REQUEST} for {CLICK} aborted later")));
    assert_eq!(log.sessions(), [APP_SESSION]);
    log.append(&log_line(&format!("Permission request {REQUEST} for {CLICK} aborted")));
    assert_eq!(log.count(), 0);
}

#[test]
fn app_tool_names_have_1_to_128_characters() {
    let long = format!("mcp__{}-bbbb-4ccc-8ddd-{}__{}", "a".repeat(8), "e".repeat(12), "n".repeat(23));
    assert_eq!(long.len(), 66);
    let other = |length| approval_line(OTHER_REQUEST, OTHER_APP_SESSION, &"x".repeat(length));
    let log = AppLog::new(&(approval_line(REQUEST, APP_SESSION, &long) + &other(129)));
    assert_eq!(log.approvals(), [approval(APP_SESSION, &long, NOW)]);
    log.append(&other(128));
    assert_eq!(log.count(), 2);
}

#[test]
fn a_request_emitted_twice_and_answered_once_is_closed() {
    let log = AppLog::new(&first_approval().repeat(2));
    assert_eq!(log.count(), 1);
    log.append(&received(REQUEST));
    assert_eq!(log.count(), 0);
}

#[test]
fn format_changed_shows_responses_with_no_request_lines_since_the_last_reset() {
    let log = AppLog::new(&(received(REQUEST) + &received(OTHER_REQUEST)));
    assert!(!log.read().format_changed);
    log.append(&received(REQUEST));
    assert!(log.read().format_changed);
    log.append(&first_approval());
    assert!(!log.read().format_changed);
}

#[test]
fn app_approval_lines_wait_for_their_final_newline_across_appends() {
    let line = first_approval();
    let log = AppLog::new(&line[..19]);
    assert_eq!(log.count(), 0);
    log.append(&line[19..line.len() - 1]);
    assert_eq!(log.count(), 0);
    log.append("\n");
    assert_eq!(log.count(), 1);
    assert_eq!(log.count(), 1);
}

#[test]
fn truncation_and_replacement_clear_previous_app_approvals() {
    let log = AppLog::new(&(first_approval() + &"unrelated padding\n".repeat(10)));
    assert_eq!(log.count(), 1);
    log.write(&approval_line(OTHER_REQUEST, OTHER_APP_SESSION, "Read"));
    assert_eq!(log.sessions(), [OTHER_APP_SESSION]);
    fs::rename(log.file(), format!("{}.old", log.file())).unwrap();
    log.write(&first_approval());
    assert_eq!(log.sessions(), [APP_SESSION]);
}

#[test]
fn an_app_log_rewritten_in_place_with_a_longer_different_line_clears_previous_app_approvals() {
    let log = AppLog::new(&approval_line(OTHER_REQUEST, OTHER_APP_SESSION, "Read"));
    assert_eq!(log.sessions(), [OTHER_APP_SESSION]);
    log.write(&first_approval());
    assert_eq!(log.sessions(), [APP_SESSION]);
}

#[test]
fn unrelated_and_malformed_app_log_lines_cannot_open_or_close_approvals() {
    let log = AppLog::new(
        &[
            "Starting app\n".to_owned(),
            format!("prefix {}", first_approval()),
            first_approval().replace(" [info]", " [debug]"),
            approval_line(REQUEST, "local_not-a-uuid", CLICK),
            approval_line(&REQUEST.replacen('1', "A", 1), APP_SESSION, CLICK),
            approval_line(REQUEST, APP_SESSION, &"x".repeat(129)),
            approval_line(REQUEST, APP_SESSION, "browser:bad/tool"),
            log_line("unrelated object { address: \"https://example.invalid\" }"),
        ]
        .concat(),
    );
    assert_eq!(log.count(), 0);
    log.append(&first_approval());
    log.append(&format!("prefix {}", log_line("willQuit: handler fired, going down")));
    assert_eq!(log.count(), 1);
}

#[test]
fn missing_app_logs_and_read_errors_return_an_empty_map() {
    let log = AppLog::new("");
    fs::remove_file(log.file()).unwrap();
    assert_eq!(log.count(), 0);
    fs::create_dir(log.file()).unwrap();
    assert_eq!(log.count(), 0);
}

#[test]
fn the_initial_app_log_window_skips_old_requests_and_its_first_partial_line() {
    let last = approval_line(OTHER_REQUEST, OTHER_APP_SESSION, "ExitPlanMode");
    let log = AppLog::new(&format!("{}{}\n{last}", first_approval(), "x".repeat(1024 * 1024)));
    assert_eq!(log.approvals(), [approval(OTHER_APP_SESSION, "ExitPlanMode", NOW)]);
}

#[test]
fn an_app_log_jump_over_4_mib_resets_the_read_window_and_open_approvals() {
    let log = AppLog::new(&first_approval());
    assert_eq!(log.count(), 1);
    let last = approval_line(OTHER_REQUEST, OTHER_APP_SESSION, CLICK);
    log.append(&format!("{}\n{last}", "x".repeat(4 * 1024 * 1024)));
    assert_eq!(log.sessions(), [OTHER_APP_SESSION]);
}

#[test]
fn the_app_log_keeps_at_most_256_open_requests_and_drops_the_oldest() {
    let uuid = |index: u32| format!("{index:08x}-2222-4333-8444-555555555555");
    let lines: Vec<String> =
        (0..257).map(|index| approval_line(&uuid(index), &format!("local_{}", uuid(index)), CLICK)).collect();
    let sessions: HashSet<String> = AppLog::new(&lines.concat()).sessions().into_iter().collect();
    assert_eq!(sessions.len(), 256);
    assert!(!sessions.contains(&format!("local_{}", uuid(0))));
    assert!(sessions.contains(&format!("local_{}", uuid(256))));
}

#[test]
fn each_public_app_line_form_works_when_its_fields_or_crlf_are_split_across_reads() {
    let lines = [
        first_approval(),
        log_line(&format!("Received permission response for {REQUEST}: always (tool: {CLICK})")),
        log_line(&format!(
            "LocalSessions.respondToToolPermission: requestId={REQUEST}, decision=deny, hasUpdatedInput=false"
        )),
        log_line(&format!("Permission request {REQUEST} for {CLICK} aborted")),
        log_line("willQuit: handler fired, going down"),
    ];
    for (index, line) in lines.iter().enumerate() {
        let crlf = line.replace('\n', "\r\n");
        for split in [7, 30, 55, crlf.len() - 1].into_iter().filter(|split| *split < crlf.len()) {
            let before = usize::from(index != 0);
            let log = AppLog::new(&if index == 0 { String::new() } else { first_approval() });
            log.count();
            log.append(&crlf[..split]);
            assert_eq!(log.count(), before);
            log.append(&crlf[split..]);
            assert_eq!(log.count(), 1 - before, "{index}, split {split}");
        }
    }
}

#[test]
fn an_unrelated_unfinished_line_is_discarded_through_its_newline() {
    let log = AppLog::new(log_line("unrelated object https://example.invalid/").trim_end());
    assert_eq!(log.count(), 0);
    log.append(&first_approval());
    assert_eq!(log.count(), 0);
    log.append(&first_approval());
    assert_eq!(log.count(), 1);
}

#[test]
fn a_reset_window_without_a_newline_still_drops_its_partial_first_line_on_the_next_read() {
    let log = AppLog::new(&"x".repeat(1024 * 1024 + 20));
    assert_eq!(log.count(), 0);
    assert_eq!(log.count(), 0);
    log.append(&first_approval());
    assert_eq!(log.count(), 0);
    log.append(&approval_line(OTHER_REQUEST, OTHER_APP_SESSION, CLICK));
    assert_eq!(log.sessions(), [OTHER_APP_SESSION]);
}

/// The baseline counts the `realpath` calls. Here, a kept list comes back as the same one, and a new read makes a new one.
#[test]
fn the_live_registry_cache_holds_256_folders_and_evicts_only_an_older_one_at_the_257th() {
    let root = TempDir::new().unwrap();
    let paths: Vec<String> = (0..257).map(|index| at(&root, &index.to_string())).collect();
    for folder in &paths {
        fs::create_dir(folder).unwrap();
    }
    let registry = ClaudeRegistry::default();
    let read = |index: usize, is_unchanged: bool| {
        let missing_optional_roots = paths.iter().filter(|_| is_unchanged).cloned().collect();
        let state = WatchState {
            missing_optional_roots: Arc::new(Mutex::new(missing_optional_roots)),
            ..WatchState::default()
        };
        let scan = FileScan::trusted(state, asb_core::platform::Platform::CURRENT);
        registry.read_folder(&paths[index], false, &scan).unwrap()
    };
    let first: Vec<_> = (0..256).map(|index| read(index, false)).collect();
    // All first 256 paths are still cached. Reuse does not look at the folder or parse a record again.
    for (index, records) in first.iter().enumerate() {
        assert!(Arc::ptr_eq(&read(index, true), records), "{index}");
    }
    let last = read(256, false);
    assert!(Arc::ptr_eq(&read(256, true), &last));
    assert!(Arc::ptr_eq(&read(1, true), &first[1]));
    assert!(!Arc::ptr_eq(&read(0, true), &first[0]));
}
