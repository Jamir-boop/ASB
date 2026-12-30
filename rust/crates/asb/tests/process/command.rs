//! The tests of `asb-service.test.mjs`, `asb-package-launcher.test.mjs`, `asb-windows.test.mjs` (the dispatcher and the log), and
//! `linux-system.test.mjs:238` that need the real command.

use std::fs;
use std::io::Write as _;
use std::net::{TcpListener, TcpStream};
#[cfg(target_env = "gnu")]
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _, symlink};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use asb::engine::{EngineRun, run_engine};
use asb::engine_windows::log_to_file;
use asb::instance::{InstanceReply, ServiceRuntime};
use asb_core::folder::read_dir_sorted;
use asb_core::js;
use asb_core::memory_trim::MALLOC_ENV;
#[cfg(target_env = "gnu")]
use asb_core::memory_trim::TRIM_SETTLE_MS;
use asb_core::platform::{Env, Platform, Runtime, current_env};
#[cfg(target_env = "gnu")]
use asb_core::process::{RunOptions, run_command};
use asb_core::program;
use asb_engine::gateway::{is_private_ipv4, list_phone_addresses};
#[cfg(target_env = "gnu")]
use rustix::fs::{CWD, FileType, Mode, OFlags, mknodat};
use rustix::process::Signal;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::support::{End, Program, World, http, signal, wait_for};

const USAGE: &str = "Usage: asb [engine|agent|bridge|group|network|phone|usage|connector|features|setup|service|doctor] ... With no command, asb opens the board.\n";
/// A login with XDG autostart: the made-up `systemctl` knows no user manager.
const XDG: (&str, &str) = ("XDG_CURRENT_DESKTOP", "XFCE");
const TRAY: [(&str, &str); 2] = [("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent"), ("FAKE_PROBE_SLEEP", "3")];

pub fn write(file: &Path, text: &str) {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
}

pub fn mode(file: impl AsRef<Path>) -> u32 {
    fs::metadata(file).unwrap().permissions().mode() & 0o777
}

pub fn iso(before_ms: i64) -> String {
    js::to_iso_string((js::now_ms() - before_ms) as f64).unwrap()
}

pub fn body(reply: &InstanceReply) -> Value {
    serde_json::from_str(&js::stringify_lossless(&reply.body)).unwrap()
}

fn good(end: End) -> String {
    assert_eq!((end.code, &*end.stderr), (Some(0), ""), "{}", end.stdout);
    end.stdout
}

/// The environment that a process got at its start.
fn environ(pid: u32) -> Vec<String> {
    let bytes = fs::read(format!("/proc/{pid}/environ")).unwrap();
    String::from_utf8(bytes).unwrap().split_terminator('\0').map(str::to_owned).collect()
}

/// The programs that run below this one.
pub fn children(pid: u32) -> Vec<(u32, String)> {
    let mut children = Vec::new();
    for thread in read_dir_sorted(format!("/proc/{pid}/task")).unwrap_or_default() {
        let list = fs::read_to_string(format!("/proc/{pid}/task/{thread}/children")).unwrap_or_default();
        children.extend(list.split_whitespace().map(|child| child.parse::<u32>().unwrap()));
    }
    let command = |pid: u32| fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap_or_default().replace('\0', " ");
    children.into_iter().map(|pid| (pid, command(pid))).collect()
}

/// A CLI chat with a prompt, and with more records.
fn write_chat(world: &World, id: &str, more: &[Value]) {
    fs::create_dir_all(world.path("h/config/Claude")).unwrap();
    let prompt = json!({ "type": "user", "timestamp": iso(60_000), "sessionId": id, "cwd": "/work/cli", "entrypoint": "cli",
        "message": { "role": "user", "content": "Made-up prompt" } });
    let lines: String = std::iter::once(&prompt).chain(more).map(|record| format!("{record}\n")).collect();
    write(&world.path("h/claude/projects/project").join(format!("{id}.jsonl")), &lines);
}

fn end_of_turn(id: &str) -> Value {
    json!({ "type": "assistant", "timestamp": iso(50_000), "sessionId": id,
        "message": { "role": "assistant", "stop_reason": "end_turn", "content": "Done." } })
}

/// What an open board tells the engine.
fn open_board(world: &World) {
    let board = json!({ "clientId": "12345678-1234-4123-8123-123456789abc", "dirty": false, "profilesRevision": null,
        "profilesVisible": false, "sourcesRevision": null });
    assert_eq!(world.request("/api/agent/ui", Some(&board.to_string())).unwrap().status_code, 200);
}

/// The engine of the next function: the removal of its runtime record never ends.
#[test]
fn engine_with_a_removal_that_hangs() {
    let env = current_env();
    if !env.contains_key("ASB_TEST_REMOVAL") {
        return;
    }
    program::start(Runtime::Node);
    let mut options = EngineRun::new(&env, &env["HOME"], Platform::Linux, &env["ASB_TEST_ROOT"]);
    options.remove_record = |_, _, _| loop {
        std::thread::park();
    };
    let runtime = asb_engine::runtime().unwrap();
    let _ = tokio::task::LocalSet::new().block_on(&runtime, run_engine(options));
}

fn start_engine_with_a_removal_that_hangs(world: &World) -> Program {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", "command::engine_with_a_removal_that_hangs", "--nocapture", "--test-threads=1"]);
    let package = world.path("pkg").to_str().unwrap().to_owned();
    let env = [("ASB_TEST_REMOVAL", "hang"), ("ASB_TEST_ROOT", &*package)];
    world.start(&mut command, &env.map(|(name, value)| (name.into(), value.into())).into_iter().collect(), "")
}

/// The order of the start and of the stop, as another program sees it. `asb-engine` has the order inside of its engine.
#[test]
fn the_engine_starts_and_stops_in_the_order_of_the_contract() {
    let mut world = World::new();
    world.set(&TRAY);
    let engine = start_engine_with_a_removal_that_hangs(&world);
    let has = |text: &str| world.log().contains(text);
    let mut events = Vec::new();
    // The runtime record and the port are there before the probe of the tray, and the line on stdout comes after it.
    wait_for("the probe", || has("probe: record yes listens yes").then_some(()));
    assert_eq!(world.request("/api/service", None).unwrap().status_code, 200);
    events.push(("listen, record, probe", has("tray: "), engine.stdout().contains("ASB service")));
    engine.wait_for_stdout("ASB service: ");
    wait_for("the tray", || has("tray: board unset").then_some(()));
    events.push(("tray, line", has("tray: end"), world.record().is_some()));
    let started = Instant::now();
    signal(engine.pid, Signal::TERM);
    // The tray ends first. The record and the server are still there while the removal hangs.
    wait_for("the end of the tray", || has("tray: end").then_some(()));
    events.push(("tray stop", world.record().is_some(), TcpStream::connect(("127.0.0.1", world.port)).is_ok()));
    let end = engine.end();
    let lasted = started.elapsed();
    let expected = [("listen, record, probe", false, false), ("tray, line", false, true), ("tray stop", true, true)];
    assert_eq!(events, expected);
    // `a cleanup step that never ends stops the service 5 s after the signal and logs the step`
    assert_eq!(end.code, Some(1));
    assert!(end.stderr.contains("5 s after SIGTERM. Pending cleanup step: manifest removal."), "{}", end.stderr);
    assert!((Duration::from_millis(4500)..Duration::from_secs(9)).contains(&lasted), "{lasted:?}");
}

#[test]
fn the_service_and_the_stop_route_need_the_token_and_a_stop_writes_its_quit_marker() {
    let world = World::new();
    let engine = world.engine();
    let record = world.record().unwrap();
    assert_eq!((record.pid, record.port, record.source_token.len()), (engine.pid, world.port, 64));
    let file = world.path("h/run/asb/service.json");
    assert_eq!((mode(&file), mode(file.parent().unwrap())), (0o600, 0o700));

    let token = format!("X-ASB-Source-Token: {}", record.source_token);
    let origin = format!("Origin: http://127.0.0.1:{}", world.port);
    let send = |method: &str, route: &str, headers: &[&str], body: &str| http(world.port, method, route, headers, body);
    assert_eq!(send("GET", "/api/service", &[], "").0, 403);
    let (status, _, text) = send("GET", "/api/service", &[&token], "");
    assert_eq!((status, text), (200, format!("{{\"service\":true,\"pid\":{}}}", engine.pid)));

    let json = "Content-Type: application/json";
    let stop = "/api/engine/stop";
    assert_eq!(send("POST", stop, &[&origin, json], "{}").0, 403);
    assert_eq!(send("GET", stop, &[&token], "").0, 405);
    assert_eq!(send("POST", stop, &["Origin: http://example.com", json, &token], "{}").0, 403);
    let (status, head, _) = send("POST", stop, &[&origin, json, &token], "{\"x\":1}");
    assert_eq!(status, 400);
    assert!(head.to_ascii_lowercase().contains("cache-control: no-store\r\n"), "{head}");
    assert_eq!(world.request("/api/service", None).unwrap().status_code, 200, "it still runs");
    let (status, _, text) = send("POST", stop, &[&origin, json, &token], "{}");
    assert_eq!((status, &*text), (200, "{\"stopping\":true}"));
    good(engine.end());

    assert!(!file.exists());
    let marker = file.with_file_name("stopped.json");
    let hash = Sha256::digest(&record.source_token).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    assert_eq!(fs::read_to_string(&marker).unwrap(), format!("{{\"schema\":1,\"token\":\"{hash}\"}}\n"));
    assert_eq!(mode(marker), 0o600);
}

#[test]
fn a_stale_record_in_the_state_folder_with_a_live_pid_that_does_not_answer_is_replaced() {
    let mut world = World::new();
    world.set(&[("XDG_RUNTIME_DIR", "")]);
    let folder = world.path("h/state/asb/run");
    let file = folder.join("service.json");
    let old = ServiceRuntime { pid: std::process::id(), port: 1, source_token: "a".repeat(64) };
    let text = json!({ "schema": 1, "pid": old.pid, "port": old.port, "sourceToken": old.source_token });
    write(&file, &text.to_string());
    let engine = world.engine();
    assert_eq!(world.record().unwrap().pid, engine.pid);
    assert_eq!((mode(&file), mode(&folder), mode(world.path("h/state/asb"))), (0o600, 0o700, 0o700));
    signal(engine.pid, Signal::TERM);
    good(engine.end());
    assert!(!file.exists());
}

/// The unit runs `<launcher> service run`: the launcher replaces itself with the program (the same PID), so /proc shows what the engine got.
#[test]
fn the_engine_starts_with_the_glibc_settings_and_no_program_of_the_engine_gets_them() {
    let world = World::new();
    write_chat(&world, "first", &[]);
    let fake = fs::read_link(world.path("bin/kitty")).unwrap();
    symlink(fake, world.path("bin/pw-play")).unwrap();
    let engine = world.launch(&["service", "run"]);
    engine.wait_for_stdout("ASB service: ");
    let command = fs::read_to_string(format!("/proc/{}/cmdline", engine.pid)).unwrap();
    assert_eq!(command, format!("{}\0service\0run\0", world.path("pkg/bin/asb").display()));
    let own = environ(engine.pid);
    for (name, value) in MALLOC_ENV {
        assert!(own.contains(&format!("{name}={value}")), "{name}");
    }

    // The chat ends its turn after the first scan and with an open board, so its sound plays.
    open_board(&world);
    assert_eq!(world.request("/api/dashboard?force=1", None).unwrap().status_code, 200);
    write_chat(&world, "first", &[end_of_turn("first")]);
    let player = wait_for("the sound", || {
        world.request("/api/dashboard?force=1", None);
        world.log().lines().find(|line| line.contains("pw-play")).map(str::to_owned)
    });
    assert!(player.contains(" HOME ") && !player.contains("MALLOC_"), "{player}");
}

/// `the engine runs the last-resort GC after its first scan`: the port calls `malloc_trim` there, and a library writes a line in its place.
#[cfg(target_env = "gnu")]
#[test]
fn the_engine_gives_memory_back_after_its_first_scan_and_the_timer_never_keeps_the_process() {
    let mut world = World::new();
    let [source, library, trims] =
        ["trim.c", "trim.so", "trims"].map(|name| world.path(name).to_str().unwrap().to_owned());
    let code = "#include <stdio.h>\n#include <stdlib.h>\nint malloc_trim(size_t pad) { FILE *log = fopen(getenv(\"ASB_TEST_TRIMS\"), \"a\");\n\
        fprintf(log, \"trim %zu\\n\", pad); fclose(log); return 1; }\n";
    fs::write(&source, code).unwrap();
    let options = RunOptions::default();
    run_command("cc", &["-shared", "-fPIC", "-o", &library, &source], &options).unwrap();
    world.set(&[("LD_PRELOAD", &library), ("ASB_TEST_TRIMS", &trims)]);
    let scanned = || {
        let engine = world.engine();
        assert_eq!(world.request("/api/dashboard", None).unwrap().status_code, 200);
        engine
    };
    let engine = scanned();
    signal(engine.pid, Signal::TERM);
    good(engine.end());
    assert!(!Path::new(&trims).exists(), "the timer kept the process");

    let started = Instant::now();
    let engine = scanned();
    let text = wait_for("the trim", || fs::read_to_string(&trims).ok().filter(|text| text.ends_with('\n')));
    assert_eq!(text, "trim 0\n");
    assert!(started.elapsed() >= Duration::from_millis(TRIM_SETTLE_MS as u64), "{:?}", started.elapsed());
    signal(engine.pid, Signal::TERM);
    good(engine.end());
}

/// `asb-service.test.mjs` 1316: a library holds the rename of the marker at a pipe until this test closes it.
#[cfg(target_env = "gnu")]
#[test]
fn the_stop_begins_only_after_the_quit_marker_has_its_name_and_a_second_request_does_nothing_meanwhile() {
    let mut world = World::new();
    let [source, library, gate] =
        ["gate.c", "gate.so", "gate"].map(|name| world.path(name).to_str().unwrap().to_owned());
    let code = "#define _GNU_SOURCE\n#include <dlfcn.h>\n#include <fcntl.h>\n#include <stdlib.h>\n#include <string.h>\n#include <unistd.h>\n\
        int rename(const char *from, const char *to) { if (strstr(to, \"/stopped.json\")) { char byte; int gate = open(getenv(\"ASB_TEST_GATE\"), O_RDONLY);\n\
        while (read(gate, &byte, 1) > 0); close(gate); }\n\
        return ((int (*)(const char *, const char *))dlsym(RTLD_NEXT, \"rename\"))(from, to); }\n";
    fs::write(&source, code).unwrap();
    run_command("cc", &["-shared", "-fPIC", "-o", &library, &source], &RunOptions::default()).unwrap();
    mknodat(CWD, &*gate, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
    world.set(&[("LD_PRELOAD", &library), ("ASB_TEST_GATE", &gate)]);
    let engine = world.engine();
    let record = world.record().unwrap();
    let token = format!("X-ASB-Source-Token: {}", record.source_token);
    let origin = format!("Origin: http://127.0.0.1:{}", world.port);
    // No body and no Content-Type.
    let stop = || http(world.port, "POST", "/api/engine/stop", &[&token, &origin], "");
    let stopping = (200, "{\"stopping\":true}".to_owned());
    let (status, _, text) = stop();
    assert_eq!((status, text), stopping);
    let mut options = fs::OpenOptions::new();
    options.write(true).custom_flags(OFlags::NONBLOCK.bits() as i32);
    let gate = wait_for("the rename of the marker", || options.open(&gate).ok());
    for _ in 0..3 {
        let (status, _, text) = stop();
        assert_eq!((status, text), stopping);
        assert_eq!(world.request("/api/service", None).unwrap().status_code, 200);
    }
    let marker = world.path("h/run/asb/stopped.json");
    assert!(!marker.exists() && world.record().is_some());
    drop(gate);
    good(engine.end());
    assert!(marker.exists() && world.record().is_none());
}

/// `asb-service.test.mjs` 1349: the machine group starts before the usage. A damaged file of each writes a line, and all lines go to one pipe, as in the
/// log of a detached engine.
#[test]
fn the_lines_of_a_start_with_damaged_settings_come_in_the_order_of_its_steps() {
    let world = World::new();
    write(&world.path("h/config/asb/group.json"), "[]");
    write(&world.path("h/config/asb/usage/usage-backup.json"), "[]");
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "exec \"$0\" engine run 2>&1"]).arg(world.path("pkg/scripts/asb"));
    let engine = world.start(&mut command, &Env::new(), "");
    engine.wait_for_stdout("ASB service: ");
    signal(engine.pid, Signal::TERM);
    let said = good(engine.end());
    let mut lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.remove(0), "ASB: ASB moved an invalid group.json to group.json.bad.");
    // The start does not wait for the read of the backup settings, so its line can also come last.
    lines.sort_unstable();
    let address = format!("ASB service: http://127.0.0.1:{}", world.port);
    assert_eq!(lines, ["ASB cannot read its usage backup settings. It uses the defaults.", &address]);
}

/// `asb-service.test.mjs` 706: its last part.
#[test]
fn engine_start_finds_the_running_engine_with_no_absolute_runtime_folder() {
    for folder in [None, Some(""), Some("relative")] {
        let mut world = World::new();
        world.env.shift_remove("XDG_RUNTIME_DIR");
        world.set(folder.map(|folder| ("XDG_RUNTIME_DIR", folder)).as_slice());
        let engine = world.engine();
        let started = good(world.launch(&["engine", "start"]).end());
        assert_eq!(started, format!("ASB engine: running. PID {}, port {}.\n", engine.pid, world.port), "{folder:?}");
        assert!(world.path("h/state/asb/run/service.json").exists());
        signal(engine.pid, Signal::TERM);
        good(engine.end());
    }
}

/// The group accepts only private member addresses, so the made-up member listens on two private addresses of this machine.
#[test]
fn the_engine_exits_0_at_once_after_the_stop_request_while_a_peer_request_to_an_offline_member_is_open() {
    let addresses: Vec<_> = list_phone_addresses().unwrap().into_iter().map(|address| address.address).collect();
    let addresses: Vec<_> = addresses.into_iter().filter(|address| is_private_ipv4(address)).take(2).collect();
    if addresses.len() < 2 {
        println!("This machine has fewer than two private IPv4 addresses.");
        return;
    }
    let world = World::new();
    // Each address accepts the connection and never answers, as an offline host on Windows that does not fail fast.
    let first = TcpListener::bind((&*addresses[0], 0)).unwrap();
    let port = first.local_addr().unwrap().port();
    let seen = Arc::new(AtomicBool::new(false));
    for listener in [first, TcpListener::bind((&*addresses[1], port)).unwrap()] {
        let seen = seen.clone();
        std::thread::spawn(move || {
            let mut open = Vec::new();
            while let Ok(socket) = listener.accept() {
                open.push(socket);
                seen.store(true, Ordering::Relaxed);
            }
        });
    }
    let places: Vec<_> = addresses.iter().map(|address| json!({ "kind": "lan", "address": address })).collect();
    let member = |hex: &str, name: &str| {
        json!({ "machineId": hex.repeat(16), "name": name, "certFingerprint": hex.repeat(64), "addresses": places, "port": port,
            "addedBy": "a".repeat(16), "addedAtMs": 1 })
    };
    let group = json!({ "schema": 1, "groupId": "0123456789abcdef", "self": { "machineId": "a".repeat(16), "name": "self-host" },
        "members": [member("a", "self-host"), member("b", "offline-peer")], "removed": [], "phones": [], "removedPhones": [] });
    write(&world.path("h/config/asb/group.json"), &group.to_string());
    let engine = world.engine();
    wait_for("the request to the member", || seen.load(Ordering::Relaxed).then_some(()));
    // A group with another member has a relay. It does not get the glibc settings of the engine.
    let relay = wait_for("the relay", || {
        children(engine.pid).into_iter().find(|(_, command)| command.contains("bridge-process relay"))
    });
    let names = environ(relay.0);
    assert!(names.iter().any(|value| value.starts_with("HOME=")), "{names:?}");
    assert!(!names.iter().any(|value| value.starts_with("MALLOC_")), "{names:?}");
    assert_eq!(world.request("/api/engine/stop", Some("{}")).unwrap().status_code, 200);
    let stopped = Instant::now();
    let end = engine.end();
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    assert!(stopped.elapsed() < Duration::from_secs(2), "{:?}", stopped.elapsed());
    assert!(!end.stderr.contains("still running"), "{}", end.stderr);
}

#[test]
fn a_read_right_after_the_engine_listens_gets_rows_with_a_machine_id_so_the_phone_does_not_see_them_as_new() {
    let world = World::new();
    write_chat(&world, "first-read", &[end_of_turn("first-read")]);
    let _engine = world.launch(&["engine", "run"]);
    // The first read that the port answers.
    wait_for("the port", || TcpStream::connect(("127.0.0.1", world.port)).ok());
    let (_, _, text) = http(world.port, "GET", "/api/dashboard", &[], "");
    let dashboard: Value = serde_json::from_str(&text).unwrap();
    let rows = dashboard["threads"].as_array().unwrap();
    assert_eq!(rows.iter().map(|row| &row["id"]).collect::<Vec<_>>(), ["cli:first-read"]);
    let machine = rows[0]["machineId"].as_str().unwrap();
    assert!(machine.len() == 16 && machine.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')), "{machine}");
    assert_eq!(rows[0]["globalId"], format!("{machine}:cli:first-read"));
}

#[test]
fn xdg_install_status_and_uninstall_start_and_stop_a_real_engine_with_only_the_temporary_environment() {
    let mut world = World::new();
    world.set(&[XDG]);
    let service = |word: &str| world.launch(&["service", word]).end();
    let entry = world.path("h/config/autostart/asb-engine.desktop");
    let launcher = world.path("pkg/scripts/asb").display().to_string();
    let _guard = StopEngine(&world);
    assert_eq!(
        good(service("install")),
        format!(
            "ASB starts at login through XDG autostart. Window managers without XDG autostart must run: {launcher} engine start\n"
        )
    );
    let text = fs::read_to_string(&entry).unwrap();
    assert!(text.contains(&format!("{launcher} engine start\n")), "{text}");
    let runtime = world.record().unwrap();
    assert_eq!(world.request("/api/service", None).unwrap().status_code, 200);
    let entry_text = entry.display();
    assert_eq!(good(service("status")), format!("XDG autostart entry: {entry_text}\nEngine: running\n"));
    assert_eq!(good(service("uninstall")), "ASB XDG autostart entry is removed.\nASB engine stopped.\n");
    assert!(!entry.exists());
    assert!(!Path::new(&format!("/proc/{}", runtime.pid)).exists());
    let after = service("status");
    let expected = "XDG autostart entry: not installed\nEngine: not running\n";
    assert_eq!((after.code, &*after.stdout), (Some(3), expected));
    // Only the read-only systemctl calls: the mode check and the check of the engine start for the user service.
    let detect = "systemctl: --user show-environment\n";
    assert_eq!(world.log(), format!("{detect}systemctl: --user is-enabled asb.service\n{detect}{detect}"));
}

/// Ends the detached engine of a test that fails.
struct StopEngine<'a>(&'a World);

impl Drop for StopEngine<'_> {
    fn drop(&mut self) {
        if let Some(record) = self.0.record() {
            signal(record.pid, Signal::KILL);
        }
    }
}

#[test]
fn an_open_board_follows_a_real_engine_after_xdg_uninstall() {
    let mut world = World::new();
    world.set(&[XDG]);
    let _guard = StopEngine(&world);
    good(world.launch(&["service", "install"]).end());
    let old = world.record().unwrap();
    open_board(&world);
    good(world.launch(&["service", "uninstall"]).end());
    let next = world.record().unwrap();
    assert_ne!(next.pid, old.pid);
    let line = json!({ "pid": old.pid, "token": old.source_token });
    let mut follow = Command::new(world.path("pkg/scripts/asb"));
    let result = good(world.start(follow.arg("--follow"), &Env::new(), &format!("{line}\n")).end());
    let expected = json!({ "state": "moved", "url": format!("http://127.0.0.1:{}", next.port), "token": next.source_token, "pid": next.pid });
    assert_eq!(serde_json::from_str::<Value>(&result).unwrap(), expected);
    assert_eq!(good(world.launch(&["engine", "stop"]).end()), "ASB engine stopped.\n");
}

#[test]
fn a_bad_installed_launcher_path_changes_no_unit_or_systemd_state() {
    let mut world = World::new();
    let launcher = world.path("bad launcher").display().to_string();
    fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
    world.set(&[("ASB_INSTALLED_LAUNCHER", &launcher)]);
    let end = world.launch(&["service", "install"]).end();
    assert_eq!(end.code, Some(1));
    assert!(
        end.stderr.starts_with("ASB service: ") && end.stderr.contains("launcher path must be absolute"),
        "{}",
        end.stderr
    );
    assert!(!world.path("h/config").exists());
    assert_eq!(world.log(), "");
}

/// The board of the next test. As the real one before its window, it only reads its stdin, and a signal ends it.
#[test]
fn board_that_reads_its_stdin() {
    let env = current_env();
    let Some(log) = env.get("ASB_TEST_BOARD") else { return };
    let mut log = fs::OpenOptions::new().append(true).create(true).open(log).unwrap();
    log.write_all(b"reads\n").unwrap();
    std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
    log.write_all(b"end of stdin\n").unwrap();
}

/// The board would print an error for the end of its stdin. Many stops, because a wrong order shows only in a part of them.
#[test]
fn a_stop_of_the_launcher_signals_the_board_before_the_end_of_its_stdin() {
    const STOPS: usize = 20;
    let mut world = World::new();
    let log = world.path("board.log").to_str().unwrap().to_owned();
    world.set(&[("ASB_SYSTEM_INSTALL", "1"), ("ASB_TEST_BOARD", &log)]);
    let board = world.path("pkg/bin/asb-board");
    fs::remove_file(&board).unwrap();
    let program = std::env::current_exe().unwrap();
    let words = "--exact command::board_that_reads_its_stdin --nocapture --test-threads=1";
    fs::write(&board, format!("#!/bin/sh\nexec '{}' {words}\n", program.display())).unwrap();
    fs::set_permissions(&board, fs::Permissions::from_mode(0o755)).unwrap();
    let lines = || fs::read_to_string(&log).unwrap_or_default();
    let kept = || fs::read_to_string(world.path("h/cache/asb/board-check.json")).unwrap();
    let _engine = world.engine();
    let mut checks = Vec::new();
    for stop in 1..=STOPS {
        let launcher = world.launch(&[]);
        launcher.wait_for_stdout("ASB: ");
        wait_for("the board", || (lines().matches("reads").count() == stop).then_some(()));
        checks.push(kept());
        signal(launcher.pid, if stop % 2 == 0 { Signal::TERM } else { Signal::INT });
        assert_eq!(launcher.end().code, Some(0));
    }
    assert_eq!(lines(), "reads\n".repeat(STOPS));
    // `a SIGTERM in the first 30 s stops the board and keeps the saved board check`, and the same for SIGINT.
    checks.push(kept());
    assert!(checks.iter().all(|check| *check == checks[0]) && world.log().matches("probe: end").count() == 1);
}

/// A Claude record with token counts of one hour ago.
fn write_usage(world: &World) -> i64 {
    let at_ms = js::now_ms() - 3_600_000;
    fs::create_dir_all(world.path("h/config/Claude")).unwrap();
    let usage = json!({ "input_tokens": 10, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 50, "output_tokens": 7 });
    let record = json!({ "type": "assistant", "timestamp": iso(3_600_000), "requestId": "r-1",
        "message": { "id": "m-1", "model": "claude-test-5", "content": [], "usage": usage } });
    write(&world.path("h/claude/projects/project/usage.jsonl"), &format!("{record}\n"));
    at_ms / 3_600_000 * 3_600_000
}

#[test]
fn the_engine_keeps_a_usage_ledger_and_daily_backups_in_its_config_folder() {
    let world = World::new();
    let hour_ms = write_usage(&world);
    let engine = world.engine();
    let read = |file: &Path| serde_json::from_str::<Value>(&fs::read_to_string(file).unwrap()).unwrap();
    let export = world.path("h/usage-export.json");
    let out = good(world.launch(&["usage", "export", export.to_str().unwrap()]).end());
    assert_eq!(out, format!("Saved the usage of 1 machine (1 hour) to {}.\n", export.display()));
    let ledger = world.path("h/config/asb/usage/usage-ledger.json");
    assert_eq!(mode(&ledger), 0o600);
    let saved = read(&ledger);
    assert_eq!(saved["self"]["records"], json!([[hour_ms, "claude", "claude-test-5", 10, 1000, 50, 7]]));
    assert_eq!(saved["self"]["machineId"], read(&export)["machines"][0]["machineId"]);

    let folder = world.path("h/config/asb/usage/backups");
    let status = body(&world.request("/api/usage/backup", None).unwrap());
    assert_eq!((&status["path"], &status["defaultPath"]), (&json!(folder), &json!(folder)));
    assert_eq!((&status["enabled"], &status["files"]), (&json!(true), &json!([])));
    let out = good(world.launch(&["usage", "backup", "now"]).end());
    let files = read_dir_sorted(&folder).unwrap();
    let [file] = &files[..] else { panic!("{files:?}") };
    let form = r"^asb-usage-[A-Za-z0-9][A-Za-z0-9._-]{0,31}-[0-9a-f]{8}-\d{4}-\d{2}-\d{2}\.json$";
    assert!(regex::Regex::new(form).unwrap().is_match(file), "{file}");
    assert_eq!(out, format!("Saved the usage of 1 machine (1 hour) to {}.\n", folder.join(file).display()));
    assert_eq!(mode(folder.join(file)), 0o600);
    signal(engine.pid, Signal::TERM);
    good(engine.end());
}

#[test]
fn the_engine_sends_question_text_with_text_1_only_while_the_phone_text_switch_is_on() {
    let mut world = World::new();
    world.set(&[("CLAUDE_CONFIG_DIR", "")]);
    let (id, question) = ("cccccccc-dddd-4eee-8fff-000000000001", "Made-up question: blue or green?");
    let prompt = json!({ "type": "user", "timestamp": iso(60_000), "sessionId": id, "cwd": "/work/made-up", "entrypoint": "cli",
        "message": { "role": "user", "content": "Made-up task" } });
    let ask = json!({ "type": "tool_use", "id": "ask-1", "name": "AskUserQuestion", "input": { "questions": [{ "question": question }] } });
    let asked =
        json!({ "type": "assistant", "timestamp": iso(30_000), "message": { "role": "assistant", "content": [ask] } });
    write(&world.path(&format!("h/.claude/projects/made-up/{id}.jsonl")), &format!("{prompt}\n{asked}\n"));
    let local = "local_00000000-0000-4000-8000-000000000001";
    let session = json!({ "sessionId": local, "cliSessionId": id, "cwd": "/work/made-up", "title": "Made-up chat",
        "createdAt": js::now_ms() - 120_000, "lastActivityAt": js::now_ms() });
    let sessions = "h/config/Claude/claude-code-sessions/account-1/org-1";
    write(&world.path(&format!("{sessions}/{local}.json")), &session.to_string());
    let phone = world.path("h/config/asb/phone.json");
    write(&phone, r#"{"schema":2,"enabled":false,"bindAddresses":[],"port":4630,"devices":[],"sendText":true}"#);
    let _engine = world.engine();
    let texts = |query: &str| -> Vec<Value> {
        let dashboard = body(&world.request(&format!("/api/dashboard{query}"), None).unwrap());
        let rows = dashboard["threads"].as_array().unwrap().iter();
        rows.filter_map(|row| row.get("questionText").cloned()).filter(|text| text != "").collect()
    };
    let save = |is_on: bool| {
        let settings = json!({ "enabled": false, "bindAddresses": [], "port": 4630, "sendText": is_on });
        world.request("/api/phone/settings", Some(&settings.to_string())).unwrap()
    };
    let has_text = || texts("?text=1").contains(&json!(question)).then_some(());
    wait_for("the text", has_text);
    assert!(texts("").is_empty());
    let off = save(false);
    assert_eq!((off.status_code, &body(&off)["sendText"]), (200, &json!(false)));
    assert!(texts("?text=1").is_empty());
    let saved: Value = serde_json::from_str(&fs::read_to_string(&phone).unwrap()).unwrap();
    let mut keys: Vec<_> = saved.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["answer", "approve", "bindAddresses", "devices", "enabled", "port", "schema", "sendText"]);
    assert_eq!(saved["sendText"], json!(false));
    assert_eq!(save(true).status_code, 200);
    wait_for("the text again", has_text);
    assert!(texts("").is_empty());
}

#[test]
fn an_unknown_command_prints_the_usage_and_starts_nothing_and_the_usage_names_only_real_commands() {
    let world = World::new();
    for args in [&["--help"][..], &["-h"], &["help"], &["servce", "install"]] {
        let End { code, stdout, stderr, .. } = world.launch(args).end();
        assert_eq!((code, &*stdout, &*stderr), (Some(2), "", USAGE), "{args:?}");
    }
    assert!(world.files().keys().all(|file| file == "run"), "{:?}", world.files());
    assert_eq!(world.log(), "");
    let commands = USAGE.split_once('[').unwrap().1.split_once(']').unwrap().0;
    for command in commands.split('|') {
        assert_ne!(world.launch(&[command]).end().stderr, USAGE, "{command}");
    }
}

/// The launcher script in a package with a made-up program, which prints its arguments and its glibc settings.
struct Launcher {
    folder: tempfile::TempDir,
    shell: &'static [&'static str],
}

const PRINTS: &str = "#!/bin/sh\n[ \"$1\" = --help ] && exit CODE\nprintf '%s|' NAME \"$@\"\nenv | grep ^MALLOC_ | sort | tr '\\n' ' '\n";

impl Launcher {
    fn new(shell: &'static [&'static str]) -> Self {
        let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let scripts = folder.path().join("the package's $(folder)/scripts");
        fs::create_dir_all(&scripts).unwrap();
        fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../scripts/asb"), scripts.join("asb")).unwrap();
        // A link of a link, as `/usr/bin/asb` and a link of the user.
        symlink(scripts.join("asb"), folder.path().join("first")).unwrap();
        symlink("first", folder.path().join("asb link")).unwrap();
        let launcher = Self { folder, shell };
        launcher.add_program("asb", 2);
        launcher
    }

    /// `code` is the answer to `--help`.
    fn add_program(&self, name: &str, code: u8) {
        let file = self.folder.path().join("the package's $(folder)/bin").join(name);
        write(&file, &PRINTS.replace("NAME", name).replace("CODE", &code.to_string()));
        fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let mut command = Command::new(self.shell[0]);
        command
            .args(&self.shell[1..])
            .arg(self.folder.path().join("asb link"))
            .args(args)
            .env_clear()
            .envs(env.iter().copied());
        let End { stdout, stderr, .. } = Program::start(command.stdin(Stdio::null())).end();
        assert_eq!(stderr, "");
        stdout
    }
}

/// `sh` of Debian, Alpine, and Fedora. A system without one of them tests the others.
const SHELLS: [&[&str]; 3] = [&["dash"], &["busybox", "sh"], &["bash", "--posix"]];

fn each_launcher(check: impl Fn(&Launcher)) {
    let is_there = |name: &str| ["/usr/bin", "/bin"].iter().any(|folder| Path::new(folder).join(name).exists());
    let shells: Vec<_> = SHELLS.into_iter().filter(|shell| is_there(shell[0])).collect();
    assert!(!shells.is_empty());
    shells.into_iter().for_each(|shell| check(&Launcher::new(shell)));
}

#[test]
fn the_launcher_starts_only_the_engine_commands_with_the_glibc_settings() {
    each_launcher(|launcher| {
        let path = ("PATH", "/usr/bin:/bin");
        for args in [["service", "run"], ["engine", "run"]] {
            let line = |values: &str| format!("asb|{}|{values}", args.join("|"));
            let malloc = "MALLOC_MMAP_THRESHOLD_=131072 MALLOC_TRIM_THRESHOLD_=131072 ";
            assert_eq!(launcher.run(&args, &[path]), line(&format!("MALLOC_ARENA_MAX=2 {malloc}")));
            // A glibc setting that the user set stays, also an empty one.
            let own = launcher.run(&args, &[path, ("MALLOC_ARENA_MAX", "8")]);
            assert_eq!(own, line(&format!("MALLOC_ARENA_MAX=8 {malloc}")));
            let own = launcher.run(&args, &[path, ("MALLOC_TRIM_THRESHOLD_", "")]);
            assert_eq!(own, line("MALLOC_ARENA_MAX=2 MALLOC_MMAP_THRESHOLD_=131072 MALLOC_TRIM_THRESHOLD_= "));
        }
        for args in [
            &[][..],
            &["engine", "start"],
            &["engine", "status"],
            &["engine", "stop"],
            &["service", "install"],
            &["service", "status"],
            &["service", "run", "extra"],
            &["engine", "run", "extra"],
            &["doctor"],
            &["agent", "list"],
            &["setup"],
            &["--package", "install"],
            // Each argument arrives as it is.
            &["bridge", "install", "--codex-home", "/x/Codex home's $(not-a-command)", "", "--claude"],
        ] {
            let words: String = args.iter().map(|arg| format!("{arg}|")).collect();
            // `printf` with no more arguments.
            assert_eq!(launcher.run(args, &[path]), format!("asb|{words}"), "{args:?}");
        }
    });
}

/// No baseline test: the baseline searches Node.js here.
#[test]
fn the_launcher_takes_the_static_program_only_when_the_other_one_does_not_start() {
    each_launcher(|launcher| {
        let run = |env: &[(&str, &str)]| launcher.run(&["engine", "run"], env);
        launcher.add_program("asb-musl", 2);
        assert!(run(&[]).starts_with("asb|engine|run|"), "with no PATH too");
        launcher.add_program("asb", 1);
        assert!(run(&[]).starts_with("asb-musl|engine|run|MALLOC_ARENA_MAX=2 "));
        // The loader of the program is not there.
        let program = launcher.folder.path().join("the package's $(folder)/bin/asb");
        fs::write(&program, "#!/nonexistent/loader\n").unwrap();
        assert!(run(&[]).starts_with("asb-musl|engine|run|"));
        fs::remove_file(program).unwrap();
        assert!(run(&[]).starts_with("asb-musl|engine|run|"));
    });
}

#[test]
fn the_launcher_adds_the_system_folders_after_the_path_of_the_caller() {
    let world = World::new();
    let engine = world.engine();
    let path = format!("PATH={}:/usr/local/bin:/usr/bin:/bin", world.env["PATH"]);
    assert!(environ(engine.pid).contains(&path));
}

/// `only the window launcher asks for the kept board check`: the engine must probe at each start.
#[test]
fn only_the_window_launcher_asks_for_the_kept_board_check() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut users = Vec::new();
    for name in read_dir_sorted(sources).unwrap() {
        let folder = sources.join(&name).join("src");
        for file in asb_core::folder::read_dir_recursive(folder.to_str().unwrap()).unwrap_or_default() {
            let text = fs::read(folder.join(&file)).unwrap_or_default();
            if String::from_utf8_lossy(&text).contains("cached_board_check(") {
                users.push(format!("{name}/{file}"));
            }
        }
    }
    users.sort();
    assert_eq!(users, ["asb-core/linux_system.rs", "asb/desktop.rs"]);
}

/// The program of the next test: one line of output, and an error that ends it.
#[test]
fn program_with_a_log() {
    let env = current_env();
    let Some(log) = env.get("ASB_TEST_LOG") else { return };
    program::start(Runtime::Node);
    log_to_file(log).unwrap();
    program::log(&env["ASB_TEST_LINE"]);
    program::uncaught(program::Origin::Exception, "Error", "log test failure");
}

#[test]
fn the_windows_engine_log_keeps_the_output_and_the_error_and_the_next_start_keeps_it_as_engine_log_1() {
    let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let log = folder.path().join("state/engine.log");
    let run = |line: &str| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "command::program_with_a_log", "--nocapture", "--test-threads=1"]);
        let end = Program::start(command.env("ASB_TEST_LOG", &log).env("ASB_TEST_LINE", line)).end();
        assert_eq!(end.code, Some(1));
        fs::read_to_string(&log).unwrap()
    };
    let first = run("first run");
    assert_eq!(first, "first run\nuncaughtException: Error: log test failure\n");
    assert_eq!(run("second run"), first.replace("first", "second"));
    assert_eq!(fs::read_to_string(folder.path().join("state/engine.log.1")).unwrap(), first);
}
