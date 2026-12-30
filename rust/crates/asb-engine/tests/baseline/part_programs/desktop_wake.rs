//! `test/desktop-wake.test.mjs` without the tests of the server. The `claude` of these tests is a small shell script in a temporary app folder. It only
//! waits for the end of its input: the test writes its events into its output and its record into a temporary registry.

use std::cell::RefCell;
use std::fs::{self, Permissions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use asb_core::claude::registry::ClaudeRegistry;
use asb_core::process::{pid_alive, process_start, random_uuid, start};
use asb_core::resume::ResumeReply;
use asb_engine::wake::*;
use rustix::process::{Pid, PidfdFlags, PidfdGetfdFlags, Signal, kill_process, pidfd_getfd, pidfd_open};
use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::support::{at, env, names};

const MODEL: &str = "claude-made-up-5";
const HOUR_MS: i64 = 3_600_000;

fn write(file: &str, text: &str, mode: u32) {
    fs::write(file, text).unwrap();
    fs::set_permissions(file, Permissions::from_mode(mode)).unwrap();
}

/// A temporary home with the wake files, a Claude profile, the app folder with the made-up program, and the session folder.
struct Place {
    home: TempDir,
    key: String,
}

impl Place {
    fn new() -> Self {
        let place = Self { home: TempDir::new().unwrap(), key: format!("asb-wake-marker-{}", random_uuid()) };
        for folder in ["asb", "profile/sessions", "work", "proc", "app/claude-code/2.1.10/abc123"] {
            fs::create_dir_all(place.at(folder)).unwrap();
        }
        let config = json!({ "baseUrl": "http://127.0.0.1:9", "configDir": place.at("profile") });
        write(&place.at("asb/wake.json"), &config.to_string(), 0o600);
        write(&place.at("asb/wake-key"), &format!("{}\n", place.key), 0o600);
        // With a file `stay`, the program goes on after the end of its input.
        let (runs, stay, ends) = (place.at("runs"), place.at("stay"), place.at("ends"));
        let program = format!(
            "#!/bin/sh\necho $$ >> '{runs}'\nwhile read -r _; do :; done\n\
             while [ -e '{stay}' ]; do sleep 0.02; done\necho $$ >> '{ends}'\n"
        );
        write(&place.binary(), &program, 0o755);
        place
    }

    fn at(&self, part: &str) -> String {
        at(&self.home, part)
    }

    fn binary(&self) -> String {
        self.at("app/claude-code/2.1.10/abc123/claude")
    }

    fn pids(&self, file: &str) -> Vec<u32> {
        let text = fs::read_to_string(self.at(file)).unwrap_or_default();
        text.split_terminator('\n').filter_map(|line| line.parse().ok()).collect()
    }

    /// The program that started last.
    async fn pid(&self, count: usize) -> u32 {
        until("a start", || self.pids("runs").len() == count).await;
        self.pids("runs")[count - 1]
    }

    fn put_record(&self, pid: u32, fields: serde_json::Value) {
        let record = with(&json!({ "pid": pid, "procStart": process_start(pid), "name": "made-up" }), fields);
        let file = self.at(&format!("profile/sessions/{pid}.json"));
        write(&format!("{file}.new"), &record.to_string(), 0o600);
        fs::rename(format!("{file}.new"), file).unwrap();
    }

    /// The record of the made-up program, as Claude Code writes it.
    fn register(&self, pid: u32, session: &WakeSession, status: &str) {
        let updated = asb_core::js::now_ms();
        self.put_record(
            pid,
            json!({ "sessionId": session.cli_session_ids[0], "entrypoint": "sdk-cli", "kind": "interactive", "status": status,
                "statusUpdatedAt": updated, "peerProtocol": 1, "messagingSocketPath": self.at("made-up.sock") }),
        );
    }

    fn session(&self) -> WakeSession {
        WakeSession {
            external_id: format!("local_{}", random_uuid()),
            cwd: self.at("work"),
            cli_session_ids: vec![random_uuid()],
            permission_mode: "acceptEdits".into(),
            model: MODEL.into(),
        }
    }

    fn folders(&self) -> WakePlace {
        WakePlace { app_dir: self.at("app"), config_dir: self.at("profile") }
    }
}

/// The wake with short times, its log lines, and the added time of its clock.
struct Service {
    wake: DesktopWake,
    logs: Rc<RefCell<Vec<String>>>,
    offset: Arc<AtomicI64>,
}

impl Service {
    fn new(place: &Place, change: impl FnOnce(&mut WakeOptions)) -> Self {
        let (home, path) = (place.at("home"), std::env::var("PATH").unwrap());
        // The engine can run inside a Claude session: none of these go to the process.
        let env = env(&[
            ("PATH", &path),
            ("HOME", &home),
            ("XDG_CONFIG_HOME", "/made-up/config"),
            ("LANG", "C.UTF-8"),
            ("CLAUDE_CODE_ENTRYPOINT", "claude-desktop-3p"),
            ("CLAUDE_CODE_HOST_PORT", "1"),
            ("ANTHROPIC_API_KEY", "made-up"),
            ("NODE_OPTIONS", ""),
        ]);
        let (logs, offset) = (Rc::<RefCell<Vec<String>>>::default(), Arc::new(AtomicI64::new(0)));
        let (kept, added) = (logs.clone(), offset.clone());
        let mut options = WakeOptions::new(&env, &home, Arc::new(ClaudeRegistry::default()));
        options.folder = place.at("asb");
        options.proc_dir = place.at("proc");
        options.now = Arc::new(move || asb_core::js::now_ms() + added.load(Ordering::SeqCst));
        options.poll = Duration::from_millis(25);
        options.grace = Duration::from_millis(300);
        options.idle = Duration::from_secs(3);
        options.log = Box::new(move |line| kept.borrow_mut().push(line.to_owned()));
        change(&mut options);
        Self { wake: DesktopWake::new(options), logs, offset }
    }

    async fn reply_in(&self, session: &WakeSession, place: WakePlace) -> ResumeReply {
        let config = self.wake.config().await.unwrap().unwrap();
        self.wake.wake(session.clone(), place, config).await.unwrap()
    }

    async fn reply(&self, place: &Place, session: &WakeSession) -> ResumeReply {
        self.reply_in(session, place.folders()).await
    }

    /// The log lines without the name of the session and the process ID.
    fn log(&self) -> Vec<String> {
        let logs = self.logs.borrow();
        let text = |line: &String| line.splitn(3, ' ').last().unwrap().split(", PID").next().unwrap().to_owned();
        logs.iter().map(text).collect()
    }

    fn has_log(&self, part: &str) -> bool {
        self.logs.borrow().iter().any(|line| line.contains(part))
    }
}

/// A test that fails leaves no program.
impl Drop for Service {
    fn drop(&mut self) {
        self.wake.close();
    }
}

fn refusal(message: &str, code: Option<&'static str>) -> ResumeReply {
    ResumeReply::Refused { message: message.into(), code }
}

/// Writes into the output of the program, as the program itself does. The output is a socket, which no path opens.
pub(crate) fn print(pid: u32, text: &str) {
    let process = pidfd_open(Pid::from_raw(pid.cast_signed()).unwrap(), PidfdFlags::empty()).unwrap();
    let mut output = fs::File::from(pidfd_getfd(process, 1, PidfdGetfdFlags::empty()).unwrap());
    output.write_all(text.as_bytes()).unwrap();
}

/// What `spawn` of Node.js gives for `['pipe', 'pipe', 'ignore']`: two sockets, and the null device for read and write.
fn has_files_of_node(pid: u32) -> bool {
    let link = |file: u8| fs::read_link(format!("/proc/{pid}/fd/{file}")).unwrap().to_str().unwrap().to_owned();
    let info = fs::read_to_string(format!("/proc/{pid}/fdinfo/2")).unwrap();
    let flags = info.lines().find_map(|line| line.strip_prefix("flags:")).unwrap().trim();
    [0, 1].iter().all(|file| link(*file).starts_with("socket:")) && link(2) == "/dev/null" && flags.ends_with('2')
}

pub(crate) const INIT: &str = "{\"type\":\"system\",\"subtype\":\"init\"}\n";
pub(crate) const ASSISTANT: &str = "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[]}}\n";
pub(crate) const RESULT: &str = "{\"type\":\"result\",\"subtype\":\"success\"}\n";

pub(crate) fn cmdline(pid: u32) -> Vec<String> {
    let bytes = fs::read(format!("/proc/{pid}/cmdline")).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    text.split_terminator('\0').map(str::to_owned).collect()
}

async fn until_dead(pid: u32) {
    until("the end of the program", || !pid_alive(pid)).await;
}

/// Another live process, for a record in the registry. It ends with the test.
pub struct Holder(pub std::process::Child);

impl Holder {
    pub fn new() -> Self {
        let mut command = Command::new("sleep");
        Self(start(command.arg("600").stdin(Stdio::null()).stdout(Stdio::null())).unwrap())
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn the_wake_config_is_a_private_file_of_this_user_with_a_safe_base_url_and_one_claude_profile() {
    let folder = TempDir::new().unwrap();
    let (dir, file) = (at(&folder, ""), at(&folder, "wake.json"));
    assert_eq!(read_wake_config(&dir).unwrap(), None);
    for base_url in ["http://127.0.0.1:8317", "http://localhost:1", "http://[::1]:2", "https://proxy.example"] {
        write(&file, &json!({ "baseUrl": base_url, "configDir": "/made/up/../profile" }).to_string(), 0o600);
        let wanted = WakeConfig { base_url: base_url.into(), config_dir: "/made/profile".into() };
        assert_eq!(read_wake_config(&dir).unwrap(), Some(wanted));
    }
    let good = json!({ "baseUrl": "http://127.0.0.1:1", "configDir": "/p" });
    write(&file, &good.to_string(), 0o644);
    assert!(read_wake_config(&dir).unwrap().is_some());
    // Omitting configDir or setting "*" covers any Claude profile.
    for wildcard in
        [json!({ "baseUrl": "http://127.0.0.1:1" }), json!({ "baseUrl": "http://127.0.0.1:1", "configDir": "*" })]
    {
        write(&file, &wildcard.to_string(), 0o600);
        let config = read_wake_config(&dir).unwrap().unwrap();
        assert_eq!(config, WakeConfig { base_url: "http://127.0.0.1:1".into(), config_dir: "*".into() });
        assert!(config.matches("/any/profile"));
        assert!(config.matches("/another/profile"));
    }
    let url = |url: &str| with(&good, json!({ "baseUrl": url })).to_string();
    for (text, mode) in [
        (good.to_string(), 0o620),
        (good.to_string(), 0o602),
        (url("http://10.0.0.2:1"), 0o600),
        (url("http://proxy.example"), 0o600),
        (url("ftp://127.0.0.1"), 0o600),
        (url("https://user:pass@proxy.example"), 0o600),
        (json!({ "configDir": "/p" }).to_string(), 0o600),
        (with(&good, json!({ "configDir": "relative" })).to_string(), 0o600),
        (with(&good, json!({ "configDir": 1 })).to_string(), 0o600),
        (with(&good, json!({ "token": "x" })).to_string(), 0o600),
        ("not json".into(), 0o600),
        ("[]".into(), 0o600),
    ] {
        write(&file, &text, mode);
        let error = read_wake_config(&dir).unwrap_err();
        assert!(matches!(error, WakeConfigError::Unsafe(_)), "{text} {error:?}");
    }
    fs::remove_file(&file).unwrap();
    write(&at(&folder, "real.json"), &good.to_string(), 0o600);
    symlink(at(&folder, "real.json"), &file).unwrap();
    let message = "ASB cannot read wake.json: it must be a regular file, not a symlink.";
    assert_eq!(read_wake_config(&dir).unwrap_err().to_string(), message);
    // No baseline test: a folder, and a pipe that nobody writes to.
    let message = "wake.json must be a regular file of this user.";
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert_eq!(read_wake_config(&dir).unwrap_err().to_string(), message);
    fs::remove_dir(&file).unwrap();
    rustix::fs::mknodat(rustix::fs::CWD, &file, rustix::fs::FileType::Fifo, 0o600.into(), 0).unwrap();
    assert_eq!(read_wake_config(&dir).unwrap_err().to_string(), message);
}

#[test]
fn the_config_is_read_again_at_each_check_and_another_system_has_no_wake() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |_| {});
        assert_eq!(service.wake.config().await.unwrap().unwrap().base_url, "http://127.0.0.1:9");
        let config = json!({ "baseUrl": "https://other.example", "configDir": "/p" });
        write(&place.at("asb/wake.json"), &config.to_string(), 0o600);
        assert_eq!(service.wake.config().await.unwrap().unwrap().base_url, "https://other.example");
        fs::remove_file(place.at("asb/wake.json")).unwrap();
        assert_eq!(service.wake.config().await.unwrap(), None);
        write(&place.at("asb/wake.json"), "not json", 0o600);
        assert_eq!(service.wake.config().await.unwrap_err().to_string(), "wake.json is not valid JSON.");
        let windows = Service::new(&place, |options| options.platform = asb_core::platform::Platform::Windows);
        assert_eq!(windows.wake.config().await.unwrap(), None);
    });
}

#[test]
fn the_binary_is_the_newest_pinned_app_binary_inside_its_folder_never_another_one() {
    let folder = TempDir::new().unwrap();
    let app_dir = folder.path().canonicalize().unwrap().to_str().unwrap().to_owned();
    assert_eq!(wake_binary(&app_dir), None);
    let put = |version: &str, hash: &str, mode: u32| {
        let folder = at(&app_dir, &format!("claude-code/{version}/{hash}"));
        fs::create_dir_all(&folder).unwrap();
        write(&at(&folder, "claude"), "#!/bin/sh\n", mode);
        at(&folder, "claude")
    };
    let older = put("2.1.9", "aa", 0o755);
    assert_eq!(wake_binary(&app_dir), Some(older));
    let newer = put("2.1.10", "bb", 0o755);
    put("2.1.11", "cc", 0o644);
    put("not-a-version", "dd", 0o755);
    assert_eq!(wake_binary(&app_dir).as_ref(), Some(&newer));
    // A link out of the folder is not used.
    let outside = TempDir::new().unwrap();
    write(&at(&outside, "claude"), "#!/bin/sh\n", 0o755);
    fs::create_dir_all(at(&app_dir, "claude-code/2.1.12/ee")).unwrap();
    symlink(at(&outside, "claude"), at(&app_dir, "claude-code/2.1.12/ee/claude")).unwrap();
    assert_eq!(wake_binary(&app_dir), Some(newer));
}

/// The key, and each part of it with 8 letters, is not in the text.
fn has_no_key(place: &Place, what: &str, text: &[u8]) {
    for part in place.key.as_bytes().windows(8) {
        let is_there = text.windows(8).any(|window| window == part);
        assert!(!is_there, "a part of the key is in {what}");
    }
}

/// The key is in no file of the home but `wake-key`.
fn no_file_has_the_key(place: &Place, folder: &str) {
    for name in names(folder) {
        let file = at(folder, &name);
        let info = fs::symlink_metadata(&file).unwrap();
        if info.is_dir() {
            no_file_has_the_key(place, &file);
        } else if info.is_file() && name != "wake-key" {
            has_no_key(place, &file, &fs::read(&file).unwrap());
        }
    }
}

#[test]
fn a_wake_starts_the_pinned_binary_with_a_clean_env_and_the_row_flags_and_ends_after_its_turn() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |_| {});
        let session = place.session();
        // The automatic machine update waits while this is true.
        assert!(!service.wake.is_running());
        let reply = service.reply(&place, &session).await;
        assert_eq!(reply, ResumeReply::Opened);
        assert!(service.wake.is_running());
        let pid = place.pid(1).await;
        let id = &*session.cli_session_ids[0];
        let binary = fs::canonicalize(place.binary()).unwrap();
        let wanted = [
            "/bin/sh",
            binary.to_str().unwrap(),
            "--resume",
            id,
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-prompts",
            "none",
            "--permission-mode",
            "acceptEdits",
            "--model",
            MODEL,
        ];
        assert_eq!(cmdline(pid), wanted);
        let cwd = fs::read_link(format!("/proc/{pid}/cwd")).unwrap();
        assert_eq!(cwd, fs::canonicalize(place.at("work")).unwrap());
        assert!(has_files_of_node(pid));
        // The environment of the start: only here is the key.
        let environ = String::from_utf8(fs::read(format!("/proc/{pid}/environ")).unwrap()).unwrap();
        let mut variables: Vec<_> = environ.split_terminator('\0').map(|item| item.split_once('=').unwrap()).collect();
        variables.sort_unstable();
        let is_app = |name: &str| ["CLAUDE", "ANTHROPIC", "NODE"].iter().any(|start| name.starts_with(start));
        let app: Vec<_> = variables.iter().filter(|(name, _)| is_app(name)).copied().collect();
        let profile = place.at("profile");
        let is_wanted = app
            == [
                ("ANTHROPIC_AUTH_TOKEN", &*place.key),
                ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9"),
                ("CLAUDE_CONFIG_DIR", &profile),
            ];
        assert!(is_wanted, "{:?}", app.iter().map(|(name, _)| name).collect::<Vec<_>>());
        let others: Vec<_> = variables.iter().map(|(name, _)| *name).filter(|name| !is_app(name)).collect();
        assert_eq!(others, ["HOME", "LANG", "PATH", "XDG_CONFIG_HOME"]);
        place.register(pid, &session, "idle");
        // A second open while it runs starts nothing: the session is live.
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Live);
        assert_eq!(place.pids("runs").len(), 1);
        place.register(pid, &session, "busy");
        print(pid, &format!("{INIT}{ASSISTANT}"));
        place.register(pid, &session, "idle");
        print(pid, RESULT);
        // The process ends after the turn and the grace.
        until_dead(pid).await;
        assert_eq!(place.pids("ends"), [pid]);
        until("no process", || !service.wake.is_running()).await;
        // Its registry record is of a process that ended, so a new wake starts again.
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Opened);
        let next = place.pid(2).await;
        place.register(next, &session, "idle");
        has_no_key(&place, "the arguments", cmdline(next).join(" ").as_bytes());
        until("the end after the idle time", || place.pids("ends").len() == 2).await;
        assert_eq!(service.log(), ["started", "ends: the turn ended.", "started", "ends: no message came."]);
        has_no_key(&place, "the log", service.logs.borrow().concat().as_bytes());
        has_no_key(&place, "the reply", format!("{reply:?}").as_bytes());
        no_file_has_the_key(&place, &place.at(""));
    });
}

/// `spawn` of Node.js throws these errors and gives only a few to its `error` event. The caller has another text for them.
#[test]
fn a_start_error_that_node_throws_is_no_reply_and_counts_as_no_start() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |_| {});
        let config = service.wake.config().await.unwrap().unwrap();
        let session = place.session();
        // The app still writes the program: ETXTBSY.
        let writer = fs::OpenOptions::new().append(true).open(place.binary()).unwrap();
        for _ in 0..WAKES_PER_HOUR {
            let failed = service.wake.wake(session.clone(), place.folders(), config.clone()).await.unwrap_err();
            assert_eq!(failed.kind(), std::io::ErrorKind::ExecutableFileBusy);
            assert!(!service.wake.is_running());
        }
        drop(writer);
        let config_with_nul = WakeConfig { base_url: "http://127.0.0.1:9/\0".into(), ..config };
        let failed = service.wake.wake(session.clone(), place.folders(), config_with_nul).await.unwrap_err();
        assert_eq!(failed.kind(), std::io::ErrorKind::InvalidInput);
        // A program with a `#!` line of a program that is not there: ENOENT.
        let script = fs::read_to_string(place.binary()).unwrap();
        write(&place.binary(), "#!/made-up/shell\n", 0o755);
        assert_eq!(service.reply(&place, &session).await, refusal("ASB could not start Claude Code.", None));
        write(&place.binary(), &script, 0o755);
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Opened);
        place.pid(1).await;
    });
}

#[test]
fn a_wake_refuses_another_profile_a_live_process_a_gone_folder_an_unknown_mode_and_the_61st_wake_in_an_hour() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |options| {
            options.idle = Duration::from_millis(100);
            options.env.insert("PATH".into(), place.at("empty-bin"));
        });
        let changed = |change: &dyn Fn(&mut WakeSession)| {
            let mut session = place.session();
            change(&mut session);
            session
        };
        let other = WakePlace { config_dir: place.at("other"), ..place.folders() };
        let text = "The wake config is for another Claude profile.";
        assert_eq!(service.reply_in(&place.session(), other).await, refusal(text, None));
        let gone = changed(&|session| session.cwd = place.at("gone"));
        for (session, text) in [
            (gone, "The session folder is gone."),
            (
                changed(&|session| session.permission_mode = "yolo".into()),
                "ASB does not know the permission mode of this session.",
            ),
            (changed(&|session| session.model.clear()), "ASB does not know the model of this session."),
            (changed(&|session| session.cli_session_ids.clear()), "ASB cannot wake this session."),
        ] {
            assert_eq!(service.reply(&place, &session).await, refusal(text, None));
        }
        let no_app = WakePlace { app_dir: place.at("no-app"), ..place.folders() };
        let text = "ASB found no Claude Code binary to wake this session.";
        assert_eq!(service.reply_in(&place.session(), no_app).await, refusal(text, None));
        // Any live process of the session: the one of the app (by its host ID), or a claude command line with one of its IDs.
        let holder = Holder::new();
        let app = place.session();
        let record =
            json!({ "sessionId": random_uuid(), "hostSessionId": app.external_id, "entrypoint": "claude-desktop-3p" });
        place.put_record(holder.0.id(), record);
        assert_eq!(service.reply(&place, &app).await, ResumeReply::Live);
        let started = place.session();
        fs::create_dir(place.at("proc/42")).unwrap();
        let args = ["/opt/claude", "--resume", &started.cli_session_ids[0].to_uppercase()].join("\0");
        fs::write(place.at("proc/42/cmdline"), args).unwrap();
        assert_eq!(service.reply(&place, &started).await, ResumeReply::Live);
        assert!(place.pids("runs").is_empty());
        // A bad key file is refused, and its text is never shown. Mode 0400 is accepted.
        write(&place.at("asb/wake-key"), &place.key, 0o644);
        let text = "wake-key must be readable only by this user (mode 0600 or 0400).";
        assert_eq!(service.reply(&place, &place.session()).await, refusal(text, None));
        write(&place.at("asb/wake-key"), &place.key, 0o400);
        let read_only = place.session();
        assert_eq!(service.reply(&place, &read_only).await, ResumeReply::Opened);
        place.pid(1).await;
        until("the exit", || !service.wake.is_running()).await;
        // Restoring 0600 so the file stays writable, and checking the per-session hourly cap with fast exits.
        fs::set_permissions(place.at("asb/wake-key"), Permissions::from_mode(0o600)).unwrap();
        let fast = Service::new(&place, |options| {
            options.idle = Duration::from_millis(10);
            options.poll = Duration::from_millis(5);
            options.start = Box::new(start_cat);
        });
        let session = place.session();
        for _ in 1..=WAKES_PER_HOUR {
            assert_eq!(fast.reply(&place, &session).await, ResumeReply::Opened);
            until("the exit", || !fast.wake.is_running()).await;
        }
        let text = "ASB woke this session 60 times in the last hour.";
        assert_eq!(fast.reply(&place, &session).await, refusal(text, Some("limit")));
        fast.offset.fetch_add(HOUR_MS, Ordering::SeqCst);
        assert_eq!(fast.reply(&place, &session).await, ResumeReply::Opened);
        has_no_key(&place, "the log", service.logs.borrow().concat().as_bytes());
        has_no_key(&place, "the log", fast.logs.borrow().concat().as_bytes());
    });
}

#[test]
fn a_wildcard_or_omitted_config_dir_wakes_a_session_from_any_profile() {
    run(async {
        let place = Place::new();
        let other_profile = place.at("other-profile");
        fs::create_dir_all(at(&other_profile, "sessions")).unwrap();
        let service = Service::new(&place, |options| {
            options.idle = Duration::from_millis(10);
            options.poll = Duration::from_millis(5);
            options.start = Box::new(start_cat);
        });
        let other_place = WakePlace { config_dir: other_profile, ..place.folders() };
        for config in
            [json!({ "baseUrl": "http://127.0.0.1:9" }), json!({ "baseUrl": "http://127.0.0.1:9", "configDir": "*" })]
        {
            write(&place.at("asb/wake.json"), &config.to_string(), 0o600);
            assert_eq!(service.reply_in(&place.session(), other_place.clone()).await, ResumeReply::Opened);
            until("the exit", || !service.wake.is_running()).await;
        }
    });
}

/// U+20C1 and U+1FAC8 are new in Unicode 17, which Node.js 24 has. No version has U+0378.
#[test]
fn a_key_can_have_a_character_of_unicode_17_and_no_unassigned_one() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |_| {});
        write(&place.at("asb/wake-key"), "made\u{378}up", 0o600);
        let text = "wake-key is missing or is not one line of text.";
        assert_eq!(service.reply(&place, &place.session()).await, refusal(text, None));
        for (count, key) in [(1, "made\u{20c1}up"), (2, "made\u{1fac8}up")] {
            write(&place.at("asb/wake-key"), key, 0o600);
            assert_eq!(service.reply(&place, &place.session()).await, ResumeReply::Opened, "{key}");
            place.pid(count).await;
            until("the exit", || !service.wake.is_running()).await;
        }
    });
}

#[test]
fn another_process_of_the_session_ends_the_hidden_one_as_soon_as_its_turn_ends() {
    run(async {
        let place = Place::new();
        let long = Duration::from_secs(60);
        let service = Service::new(&place, |options| (options.grace, options.idle) = (long, long));
        let session = place.session();
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Opened);
        let pid = place.pid(1).await;
        place.register(pid, &session, "idle");
        print(pid, ASSISTANT);
        // The app starts a second process on the same session in the turn.
        let holder = Holder::new();
        let record = json!({ "sessionId": session.cli_session_ids[0], "hostSessionId": session.external_id, "entrypoint": "claude-desktop-3p" });
        place.put_record(holder.0.id(), record);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(service.wake.owned_process(&session.cli_session_ids[0]).is_some());
        print(pid, RESULT);
        // It does not wait for the grace of 60 s.
        until_dead(pid).await;
        assert_eq!(service.log(), ["started", "ends: another process has the session."]);
    });
}

#[test]
fn a_message_that_shows_only_in_the_registry_status_at_first_keeps_the_process_past_the_idle_time() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |options| options.idle = Duration::from_millis(1500));
        let session = place.session();
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Opened);
        let pid = place.pid(1).await;
        place.register(pid, &session, "busy");
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert_eq!(service.log(), ["started"]);
        print(pid, ASSISTANT);
        place.register(pid, &session, "idle");
        print(pid, RESULT);
        until_dead(pid).await;
        assert_eq!(service.log(), ["started", "ends: the turn ended."]);
    });
}

#[test]
fn a_stopping_hidden_process_is_never_live_a_wake_waits_for_its_exit_then_starts_a_new_one() {
    run(async {
        let place = Place::new();
        fs::write(place.at("stay"), "").unwrap();
        let service = Service::new(&place, |options| options.idle = Duration::from_secs(20));
        let session = place.session();
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Opened);
        let pid = place.pid(1).await;
        place.register(pid, &session, "idle");
        // In the grace after the turn it still takes messages.
        print(pid, &format!("{ASSISTANT}{RESULT}"));
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Live);
        until("the end of the turn", || service.has_log("ends: the turn ended")).await;
        // Its input is closed, but it runs and has its registry record: no live answer, no second process.
        assert!(pid_alive(pid));
        let busy = refusal("It is stopping. Try again in a moment.", Some("busy"));
        assert_eq!(service.reply(&place, &session).await, busy);
        fs::remove_file(place.at("stay")).unwrap();
        until("the exit", || !service.wake.is_running()).await;
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Opened);
        place.pid(2).await;
        assert_eq!(place.pids("runs").len(), 2);
    });
}

const ENGINE: &str = "ASB_TEST_WAKE_ENGINE";

#[test]
fn the_hidden_process_ends_when_the_engine_process_ends() {
    const NAME: &str = "part_programs::desktop_wake::the_hidden_process_ends_when_the_engine_process_ends";
    // The engine: this test in its own process.
    if let Ok(home) = std::env::var(ENGINE) {
        let folder = |part: &str| at(&home, part);
        run(async {
            let env = env(&[("PATH", &std::env::var("PATH").unwrap()), ("HOME", &home)]);
            let mut options = WakeOptions::new(&env, &home, Arc::new(ClaudeRegistry::default()));
            (options.folder, options.proc_dir) = (folder("asb"), folder("proc"));
            let wake = DesktopWake::new(options);
            let config = wake.config().await.unwrap().unwrap();
            let session = WakeSession {
                external_id: "local_x".into(),
                cwd: folder("work"),
                cli_session_ids: vec![random_uuid()],
                permission_mode: "default".into(),
                model: MODEL.into(),
            };
            let place = WakePlace { app_dir: folder("app"), config_dir: folder("profile") };
            println!("engine: {:?}", wake.wake(session, place, config).await.unwrap());
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        return;
    }
    run(async {
        let place = Place::new();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", NAME, "--nocapture"]).env(ENGINE, place.at(""));
        let mut engine = Holder(start(command.stdin(Stdio::null()).stdout(Stdio::piped())).unwrap());
        let output = BufReader::new(engine.0.stdout.take().unwrap());
        let mut lines = output.lines().map(Result::unwrap);
        assert!(lines.any(|line| line.ends_with("engine: Opened")));
        let pid = place.pid(1).await;
        assert!(pid_alive(pid));
        engine.0.kill().unwrap();
        // The pipe of its input closes with the engine.
        until_dead(pid).await;
        assert_eq!(place.pids("ends"), [pid]);
        has_no_key(&place, "the output", lines.collect::<String>().as_bytes());
    });
}

#[test]
fn owned_process_names_only_a_running_child_that_asb_started_not_a_stopping_an_exited_or_an_unknown_one() {
    run(async {
        let place = Place::new();
        fs::write(place.at("stay"), "").unwrap();
        let service = Service::new(&place, |options| options.idle = Duration::from_secs(20));
        let session = place.session();
        let (wake, id) = (&service.wake, &*session.cli_session_ids[0]);
        assert_eq!(wake.owned_process(&random_uuid()), None);
        assert!(!wake.hold(&random_uuid()));
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Opened);
        let pid = place.pid(1).await;
        assert_eq!(wake.owned_process(id), Some(pid));
        assert_eq!(wake.owned_process(&id.to_uppercase()), Some(pid));
        assert!(wake.hold(id));
        place.register(pid, &session, "idle");
        print(pid, &format!("{ASSISTANT}{RESULT}"));
        until("the end of the turn", || service.has_log("ends: the turn ended")).await;
        // It stops: it still runs with its registry record, but it is not owned now.
        assert!(pid_alive(pid));
        assert_eq!((wake.owned_process(id), wake.hold(id)), (None, false));
        fs::remove_file(place.at("stay")).unwrap();
        until("the exit", || !wake.is_running()).await;
        assert_eq!(wake.owned_process(id), None);
    });
}

/// A start of `cat`, which ends when its input closes. No program of the app folder runs.
pub(crate) fn start_cat(claude: &WakeCommand) -> std::io::Result<WakeProcess> {
    start_claude(&WakeCommand {
        program: "/bin/cat".into(),
        args: Vec::new(),
        cwd: claude.cwd.clone(),
        env: claude.env.clone(),
    })
}

#[test]
fn the_201st_wake_in_an_hour_over_different_sessions_is_refused() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |options| {
            options.idle = Duration::from_millis(100);
            options.start = Box::new(start_cat);
        });
        for count in 1..=WAKES_PER_HOUR_ALL {
            assert_eq!(service.reply(&place, &place.session()).await, ResumeReply::Opened, "wake {count}");
        }
        let text = "ASB woke 200 sessions in the last hour. Open the session in the app, or try again later.";
        assert_eq!(service.reply(&place, &place.session()).await, refusal(text, Some("limit")));
        service.offset.fetch_add(HOUR_MS, Ordering::SeqCst);
        assert_eq!(service.reply(&place, &place.session()).await, ResumeReply::Opened);
    });
}

/// No baseline test (REQ-420): starts at the same time do not see each other, so 22 can pass. A second start of the same session is busy.
#[test]
fn three_starts_at_the_same_time_pass_the_limit_with_19_starts_before() {
    // With one thread for the file work, each start reads the limit before the first one ends its next file work, also on a busy PC.
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
    let test = async {
        let place = Place::new();
        let service = Service::new(&place, |options| options.start = Box::new(start_cat));
        for _ in 1..WAKES_PER_HOUR_ALL {
            assert_eq!(service.reply(&place, &place.session()).await, ResumeReply::Opened);
        }
        let config = service.wake.config().await.unwrap().unwrap();
        let session = place.session();
        let start = |session: &WakeSession| {
            let reply = service.wake.wake(session.clone(), place.folders(), config.clone());
            async { reply.await.unwrap() }
        };
        let (first, second, third) = (start(&session), start(&place.session()), start(&place.session()));
        let busy = refusal("ASB is already starting this session.", Some("busy"));
        assert_eq!(start(&session).await, busy);
        assert_eq!([first.await, second.await, third.await], [const { ResumeReply::Opened }; 3]);
        assert!(matches!(
            service.reply(&place, &place.session()).await,
            ResumeReply::Refused { code: Some("limit"), .. }
        ));
    };
    runtime.block_on(tokio::task::LocalSet::new().run_until(test));
}

/// No baseline test (REQ-387, REQ-421).
#[test]
fn a_program_that_cannot_start_is_refused_and_one_that_ends_by_itself_writes_no_end_line() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |_| {});
        let session = place.session();
        write(&place.binary(), "#!/made-up/missing-interpreter\n", 0o755);
        let text = "ASB could not start Claude Code.";
        // No start that failed counts for the limit.
        for _ in 0..=WAKES_PER_HOUR {
            assert_eq!(service.reply(&place, &session).await, refusal(text, None));
        }
        assert!(!service.wake.is_running() && service.log().is_empty());
        write(&place.binary(), "#!/bin/sh\nexit 1\n", 0o755);
        for count in 1..=WAKES_PER_HOUR {
            assert_eq!(service.reply(&place, &session).await, ResumeReply::Opened);
            until("the exit", || !service.wake.is_running()).await;
            assert_eq!(service.log(), vec!["started"; count]);
        }
        assert!(matches!(service.reply(&place, &session).await, ResumeReply::Refused { code: Some("limit"), .. }));
    });
}

/// No baseline test (REQ-397, a kept bug: the end of the turn is lost; and REQ-422).
#[test]
fn a_result_line_above_1_mib_is_lost_and_a_second_result_starts_the_grace_again() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |options| {
            (options.grace, options.idle) = (Duration::from_secs(5), Duration::from_secs(60));
        });
        let session = place.session();
        assert_eq!(service.reply(&place, &session).await, ResumeReply::Opened);
        let pid = place.pid(1).await;
        let long = format!("{ASSISTANT}{{\"type\":\"result\",\"result\":\"{}\"}}\n", "x".repeat(2 * 1024 * 1024));
        // The pipe takes 64 KiB at once.
        tokio::task::spawn_blocking(move || print(pid, &long)).await.unwrap();
        pass(6_000).await;
        assert_eq!(service.log(), ["started"]);
        print(pid, RESULT);
        pass(3_000).await;
        print(pid, RESULT);
        pass(3_000).await;
        assert_eq!(service.log(), ["started"]);
        pass(3_000).await;
        until("the end of the turn", || service.has_log("ends: the turn ended")).await;
    });
}

/// Lets ASB read what the program wrote, moves the timers, and lets a signal arrive.
async fn pass(ms: u64) {
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(ms)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// No baseline test: ASB answers no host request, and a process that goes on after the end of its input gets SIGTERM after 60 s.
#[test]
fn a_host_request_ends_the_process_and_one_that_does_not_end_gets_a_signal_after_60_s() {
    run(async {
        let place = Place::new();
        fs::write(place.at("stay"), "").unwrap();
        let service = Service::new(&place, |_| {});
        assert_eq!(service.reply(&place, &place.session()).await, ResumeReply::Opened);
        let pid = place.pid(1).await;
        print(pid, "{\"type\":\"control_request\",\"request\":{}}\n");
        until("the end", || service.has_log("ends: Claude asked the host for an answer")).await;
        pass(50_000).await;
        assert!(pid_alive(pid) && service.wake.is_running());
        pass(10_000).await;
        until("the exit", || !service.wake.is_running()).await;
        assert!(!pid_alive(pid));
        assert!(place.pids("ends").is_empty());
        assert_eq!(service.logs.borrow().len(), 2);
    });
}

/// No baseline test: a stopping engine closes the inputs, and a signal from outside is an exit too.
#[test]
fn close_ends_each_hidden_process() {
    run(async {
        let place = Place::new();
        let service = Service::new(&place, |options| options.idle = Duration::from_secs(60));
        assert_eq!(service.reply(&place, &place.session()).await, ResumeReply::Opened);
        assert_eq!(service.reply(&place, &place.session()).await, ResumeReply::Opened);
        place.pid(2).await;
        service.wake.close();
        until("the exits", || !service.wake.is_running()).await;
        assert_eq!(place.pids("ends").len(), 2);
        assert_eq!(service.reply(&place, &place.session()).await, ResumeReply::Opened);
        let pid = place.pid(3).await;
        kill_process(Pid::from_raw(pid.cast_signed()).unwrap(), Signal::KILL).unwrap();
        until("the exit", || !service.wake.is_running()).await;
        assert_eq!(service.log(), ["started"; 3]);
    });
}
