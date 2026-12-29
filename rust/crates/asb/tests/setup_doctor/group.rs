//! The tests of `test/asb-group.test.mjs` for `scripts/asb-group.mjs`. The ones of `asb features` and `asb setup` come with those commands.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write as _};
use std::process::{Command, Stdio};
use std::time::Duration;

use asb::group::{GroupOptions, Questions, main_with};
use asb_core::folder::read_dir_sorted;
use asb_core::machine_group::{JoinLink, group_path};
use asb_core::platform::Platform;
use asb_engine::gateway::phone_tls_dir;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use serde_json::{Value, json};
use tokio::task::LocalSet;

use super::engine::{Engine, Replies, token};
use super::lossless;

const FINGERPRINT: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn link() -> String {
    let link = JoinLink {
        group_id: "0123456789abcdef".to_owned(),
        addresses: lossless(json!([{ "kind": "lan", "address": "192.168.1.10" }])),
        port: 4630,
        fingerprint: FINGERPRINT.to_owned(),
        code: "A".repeat(27),
        name: "debian".to_owned(),
    };
    link.build()
}

fn group_status() -> Value {
    let address = |kind: &str, address: &str| json!([{ "kind": kind, "address": address }]);
    json!({ "groupId": "0123456789abcdef", "self": { "machineId": "a".repeat(16), "name": "debian" }, "networkEnabled": true, "boardSync": true,
        "members": [
            { "machineId": "a".repeat(16), "name": "debian", "online": true, "lastOkAtMs": 1, "addresses": address("lan", "192.168.1.10"),
                "isSelf": true },
            { "machineId": "b".repeat(16), "name": "homeLP", "online": false, "lastOkAtMs": 0, "addresses": address("zerotier", "10.147.0.2"),
                "isSelf": false }],
        "phones": [{ "deviceId": "0123456789ab", "name": "Pixel" }] })
}

fn phone() -> Value {
    json!({ "enabled": true, "bindAddresses": ["192.168.1.10", "10.9.9.9"], "port": 4630, "error": "", "addresses": [
            { "address": "192.168.1.10", "interface": "wlan0", "kind": "lan" },
            { "address": "10.147.0.1", "interface": "ztabc", "kind": "zerotier" }],
        "listening": [{ "kind": "lan", "address": "192.168.1.10" }] })
}

/// A reply with one more field, or with another value of a field.
fn with(mut value: Value, name: &str, field: Value) -> Value {
    value[name] = field;
    value
}

fn engine() -> Engine {
    let invite = json!({ "link": link(), "fingerprint": FINGERPRINT, "expiresAtMs": 1_790_000_000_000_i64 });
    let replies = [
        ("GET /api/group", group_status()),
        ("POST /api/group/invite", invite),
        ("POST /api/group/join", json!({ "joined": true, "groupId": "0123456789abcdef" })),
        ("POST /api/group/remove", group_status()),
        ("POST /api/group/leave", json!({ "left": true })),
        ("POST /api/group/settings", group_status()),
        ("GET /api/phone", phone()),
        ("POST /api/phone/settings", phone()),
    ];
    Engine::new(replies.into_iter().map(|(route, body)| (route.to_owned(), (200, body))).collect::<Replies>())
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    code: i32,
    out: String,
    err: String,
}

fn ok(out: &str) -> Outcome {
    Outcome { code: 0, out: out.to_owned(), err: String::new() }
}

fn refused(err: &str) -> Outcome {
    Outcome { code: 1, out: String::new(), err: err.to_owned() }
}

fn run_with(engine: &Engine, args: &[&str], answer: &str) -> Outcome {
    run_of(engine, args, &mut answer.as_bytes())
}

fn run_of(engine: &Engine, args: &[&str], input: &mut dyn Read) -> Outcome {
    let (out, err) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let home = engine.env["HOME"].clone();
    let options = GroupOptions {
        env: &engine.env,
        home: &home,
        platform: Platform::CURRENT,
        write: &|_| {},
        print: &|line| out.borrow_mut().push(line.to_owned()),
        print_error: &|line| err.borrow_mut().push(line.to_owned()),
    };
    let command = main_with(args, &options, input);
    let code = asb_engine::runtime().unwrap().block_on(LocalSet::new().run_until(command));
    Outcome { code, out: out.into_inner().join("\n"), err: err.into_inner().join("\n") }
}

fn run(engine: &Engine, args: &[&str]) -> Outcome {
    run_with(engine, args, "")
}

/// The route and the body of each POST since the last call. Each request has the token of the runtime record.
fn posts(engine: &Engine) -> Vec<(String, Value)> {
    let records = engine.take_records();
    assert!(records.iter().all(|[_, own, _]| *own == json!(token())));
    let posts = records.into_iter().filter(|[route, ..]| route.as_str().unwrap().starts_with("POST"));
    posts.map(|[route, _, body]| (route.as_str().unwrap().to_owned(), body)).collect()
}

fn post(route: &str, body: Value) -> (String, Value) {
    (format!("POST {route}"), body)
}

#[test]
fn the_group_network_and_phone_commands_check_their_arguments() {
    let engine = engine();
    let link = link();
    for args in [
        &[][..],
        &["group"],
        &["group", "join", "--force"],
        &["group", "join", "--name"],
        &["group", "join", &link, "--name"],
        &["group", "join", &link, "--force"],
        &["group", "status", "--yaml"],
        &["group", "sync"],
        &["group", "sync", "yes"],
        &["group", "sync", "on", "x"],
        &["group", "auto-update"],
        &["group", "auto-update", "yes"],
        &["group", "update", "--all"],
        &["group", "update", "a", "b"],
        &["group", "remove"],
        &["group", "invite", "x"],
        &["network", "enable"],
        &["network", "disable", "x"],
        &["agent", "status"],
        &["phone"],
        &["phone", "pair", "x"],
        &["phone", "remove"],
        &["phone", "remove", "--id"],
        &["phone", "status", "--yaml"],
    ] {
        let outcome = run(&engine, args);
        assert_eq!((outcome.code, outcome.out.as_str()), (2, ""), "{args:?}");
        assert!(outcome.err.starts_with("Usage: asb group status"));
    }
    assert_eq!(engine.take_records(), Vec::<[Value; 3]>::new());
}

#[test]
fn group_status_invite_remove_and_leave_use_the_loopback_group_routes_with_the_source_token() {
    let engine = engine();
    let status = "Group 0123456789abcdef. This machine: debian (aaaaaaaa).\nNetwork access: on.\nBoard sync: on.\nAutomatic updates: off.\n\
                  Machines:\n  debian (aaaaaaaa): this machine lan:192.168.1.10\n  homeLP (bbbbbbbb): offline zerotier:10.147.0.2\nPhones: Pixel.";
    assert_eq!(run(&engine, &["group", "status"]), ok(status));
    let json = run(&engine, &["group", "status", "--json"]).out;
    assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), group_status());
    let invite = run(&engine, &["group", "invite"]);
    let lines: Vec<&str> = invite.out.split('\n').collect();
    assert_eq!((invite.code, lines[0]), (0, format!("Join link: {}", link()).as_str()));
    assert!(lines[1].starts_with("Fingerprint: 0123 4567 89ab cdef 0123 "));
    assert!(lines[2].starts_with("The link works one time until "));
    let expected = [
        "On the other machine, run: asb group join '<link>'",
        "On Windows, run asb group join and paste the link when it asks.",
    ];
    assert_eq!(lines[3..], expected);
    assert_eq!(run(&engine, &["group", "remove", "HOMELP"]), ok("homeLP was removed from the group."));
    let missing = "asb group: No machine named workLP is in the group.";
    assert_eq!(run(&engine, &["group", "remove", "workLP"]), refused(missing));
    assert_eq!(run(&engine, &["group", "leave"]), ok("This machine left the group."));
    let expected = [
        post("/api/group/invite", json!({})),
        post("/api/group/remove", json!({ "machineId": "b".repeat(16) })),
        post("/api/group/leave", json!({})),
    ];
    assert_eq!(posts(&engine), expected);
}

#[test]
fn group_sync_posts_the_board_sync_setting_and_prints_the_line_that_group_status_prints() {
    let engine = engine();
    let off = with(group_status(), "boardSync", json!(false));
    engine.reply("POST /api/group/settings", 200, off.clone());
    assert_eq!(run(&engine, &["group", "sync", "off"]), ok("Board sync: off."));
    engine.reply("GET /api/group", 200, off);
    assert!(run(&engine, &["group", "status"]).out.contains("\nBoard sync: off.\n"));
    engine.reply("POST /api/group/settings", 200, group_status());
    assert_eq!(run(&engine, &["group", "sync", "on"]), ok("Board sync: on."));
    let expected = [false, true].map(|on| post("/api/group/settings", json!({ "boardSync": on })));
    assert_eq!(posts(&engine), expected);
    // Not in a group: the line still shows the setting of this machine.
    let alone = json!({ "groupId": "", "self": { "machineId": "a".repeat(16), "name": "debian" }, "networkEnabled": true, "boardSync": true,
        "members": [], "phones": [] });
    engine.reply("GET /api/group", 200, alone);
    let expected = "This machine is not in a group. Its suggested name is debian.\nNetwork access: on.\nBoard sync: on.\nAutomatic updates: off.";
    assert_eq!(run(&engine, &["group", "status"]), ok(expected));
}

#[test]
fn group_auto_update_and_update_post_to_the_group_routes_and_status_shows_the_version_of_each_machine() {
    let engine = engine();
    engine.reply("POST /api/group/settings", 200, with(group_status(), "autoUpdate", json!(true)));
    assert_eq!(run(&engine, &["group", "auto-update", "on"]), ok("Automatic updates: on."));
    engine.reply("POST /api/group/update", 200, group_status());
    let hint = "installs the new version now. To see the result, run: asb group status";
    assert_eq!(run(&engine, &["group", "update"]), ok(&format!("debian {hint}")));
    assert_eq!(run(&engine, &["group", "update", "homelp"]), ok(&format!("homeLP {hint}")));
    engine.reply("POST /api/group/update", 409, json!({ "error": "homeLP is offline." }));
    assert_eq!(run(&engine, &["group", "update", "homeLP"]), refused("asb group: homeLP is offline."));
    let missing = "asb group: No machine named workLP is in the group.";
    assert_eq!(run(&engine, &["group", "update", "workLP"]), refused(missing));
    let update = |id: &str| post("/api/group/update", json!({ "machineId": id.repeat(16) }));
    let expected = [post("/api/group/settings", json!({ "autoUpdate": true })), update("a"), update("b"), update("b")];
    assert_eq!(posts(&engine), expected);
    let mut value = group_status();
    let build = format!("0123456{}", "0".repeat(33));
    let states = [
        ("1.26.0", build.as_str(), json!({ "state": "running", "error": "" })),
        ("1.25.0", "", json!({ "state": "failed", "error": "The update did not finish." })),
    ];
    for (index, (version, build, update)) in states.into_iter().enumerate() {
        let member = &mut value["members"][index];
        (member["asbVersion"], member["asbBuild"], member["update"]) = (json!(version), json!(build), update);
    }
    engine.reply("GET /api/group", 200, value);
    let out = run(&engine, &["group", "status"]).out;
    assert!(out.contains("this machine lan:192.168.1.10 ASB 1.26.0 (0123456), updating\n"));
    assert!(out.contains("zerotier:10.147.0.2 ASB 1.25.0, update failed: The update did not finish.\n"));
}

#[test]
fn group_status_prints_one_message_relay_line_when_the_engine_sends_the_relay_state_and_json_keeps_the_field() {
    let engine = engine();
    let plain = run(&engine, &["group", "status"]).out;
    assert!(!plain.contains("relay"));
    let no_bun = "Message relay: not running. Bun was not found on PATH";
    for (relay, line) in [
        (json!({ "state": "running" }), "Message relay: running.".to_owned()),
        (json!({ "state": "no-bun", "bunFolders": ["/home/a/.bun/bin"] }), format!("{no_bun} or in /home/a/.bun/bin.")),
        (
            json!({ "state": "no-bun", "bunFolders": ["C:\\bun\\bin", "C:\\Users\\a\\.bun\\bin"] }),
            format!("{no_bun} or in C:\\bun\\bin or C:\\Users\\a\\.bun\\bin."),
        ),
        (json!({ "state": "no-bun", "bunFolders": [] }), format!("{no_bun}.")),
        (json!({ "state": "stopped" }), "Message relay: stopped after 5 restarts in 10 minutes.".to_owned()),
        (json!({ "state": "not-running" }), "Message relay: not running.".to_owned()),
    ] {
        let value = with(group_status(), "relay", relay);
        engine.reply("GET /api/group", 200, value.clone());
        // The other lines stay as they are; the relay line is added at the end.
        assert_eq!(run(&engine, &["group", "status"]).out, format!("{plain}\n{line}"));
        let json = run(&engine, &["group", "status", "--json"]).out;
        assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), value);
    }
}

#[test]
fn join_shows_the_inviter_fingerprint_and_asks_unless_yes_and_prints_a_name_suggestion() {
    let engine = engine();
    let link = link();
    let shown =
        "Inviter: debian\nFingerprint: 0123 4567 89ab cdef 0123 4567 89ab cdef 0123 4567 89ab cdef 0123 4567 89ab cdef";
    for answer in ["n\n", "", "yess\n"] {
        let outcome = run_with(&engine, &["group", "join", &link], answer);
        assert_eq!((outcome.code, outcome.out.as_str()), (1, shown));
        assert_eq!(outcome.err, "asb group: ASB did not join the group.");
    }
    assert_eq!(posts(&engine), []);
    let joined = format!("{shown}\nThis machine joined the group of debian.");
    assert_eq!(run_with(&engine, &["group", "join", &link], "yes\n"), ok(&joined));
    assert_eq!(run(&engine, &["group", "join", &link, "--yes", "--name", "laptop"]), ok(&joined));
    let join = |name: &str| post("/api/group/join", json!({ "link": link, "name": name }));
    assert_eq!(posts(&engine), [join(""), join("laptop")]);
    let taken = json!({ "error": "Another machine in the group has this name.", "suggestion": "laptop-2" });
    engine.reply("POST /api/group/join", 409, taken);
    let outcome = run(&engine, &["group", "join", &link, "--name", "laptop", "--yes"]);
    let expected =
        "asb group: Another machine in the group has this name. Use another name, for example: --name laptop-2";
    assert_eq!((outcome.code, outcome.err.as_str()), (1, expected));
    let outcome = run(&engine, &["group", "join", "asb://join?v=1", "--yes"]);
    assert_eq!(outcome, refused("asb group: This join link is not valid."));
}

#[test]
fn join_with_no_link_asks_for_it_because_cmd_exe_splits_a_typed_link_at_each_ampersand() {
    let engine = engine();
    let link = link();
    let asked = run_with(&engine, &["group", "join"], &format!("{link}\ny\n"));
    assert_eq!((asked.code, asked.err.as_str()), (0, ""));
    assert!(asked.out.ends_with("\nThis machine joined the group of debian."));
    // --yes does not skip the link question.
    let name = ["group", "join", "--name", "x", "--yes"];
    assert_eq!(run_with(&engine, &name, &format!("  {link}  \n")).code, 0);
    assert_eq!(run_with(&engine, &["group", "join", &link, "--name", "y"], "y\n").code, 0);
    let join = |name: &str| post("/api/group/join", json!({ "link": link, "name": name }));
    assert_eq!(posts(&engine), [join(""), join("x"), join("y")]);
    for answer in ["", "\n"] {
        assert_eq!(run_with(&engine, &["group", "join", "--yes"], answer), refused("asb group: No join link."));
    }
    let outcome = run_with(&engine, &["group", "join"], &format!("{link}\n"));
    assert_eq!(outcome.err, "asb group: ASB did not join the group.");
    assert_eq!(posts(&engine), []);
}

/// An input that gives these chunks, and then an error or its end.
struct Chunks(VecDeque<io::Result<&'static [u8]>>);

impl Read for Chunks {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let chunk = self.0.pop_front().unwrap_or(Ok(b""))?;
        buffer[..chunk.len()].copy_from_slice(chunk);
        Ok(chunk.len())
    }
}

/// Each chunk comes 130 ms after the one before it.
struct SlowChunks(Chunks);

impl Read for SlowChunks {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        std::thread::sleep(Duration::from_millis(130));
        self.0.read(buffer)
    }
}

fn answers_of(input: &mut dyn Read, count: usize) -> Vec<String> {
    let written = RefCell::new(String::new());
    let write = |text: &str| written.borrow_mut().push_str(text);
    let mut questions = Questions::new(input, &write);
    let answers: Vec<String> = (0..count).map(|index| questions.ask(&format!("{index}? "))).collect();
    assert_eq!(written.into_inner(), (0..count).map(|index| format!("{index}? ")).collect::<String>());
    answers
}

#[test]
fn one_reader_answers_all_questions_with_the_line_ends_of_node() {
    let answers = |chunks: Vec<io::Result<&'static [u8]>>, count: usize| answers_of(&mut Chunks(chunks.into()), count);
    // A line waits for its question, also when it comes in parts, and the end of the input is an empty answer.
    assert_eq!(answers(vec![Ok(b"one\ntw"), Ok(b"o\n thr"), Ok(b"ee ")], 4), ["one", "two", "three", ""]);
    // A Windows line end is one line end, also in two reads. An empty line is an answer.
    assert_eq!(answers(vec![Ok(b"a\r"), Ok(b"\nb\r\n\r\nc")], 4), ["a", "b", "", "c"]);
    assert_eq!(answers(vec![Ok(b"a\r"), Ok(b"b\n")], 2), ["a", "b"]);
    // A character in two reads.
    assert_eq!(answers(vec![Ok(b"\xc3"), Ok(b"\xa9\n")], 1), ["\u{e9}"]);
    let error = || Err(io::Error::other("made-up"));
    // Nothing after the error or the end is an answer.
    assert_eq!(answers(vec![Ok(b"yes"), error(), Ok(b"no\n")], 2), ["", ""]);
    assert_eq!(answers(vec![Ok(b"yes"), Ok(b""), Ok(b"no\n")], 2), ["yes", ""]);
    let interrupted = Err(io::Error::from(io::ErrorKind::Interrupted));
    assert_eq!(answers(vec![Ok(b"ye"), interrupted, Ok(b"s\n")], 1), ["yes"]);
}

/// A terminal gives more text after Ctrl-D. `node:readline` reads no more after the end of the input or an error, so a person who ends it joins no
/// group.
#[test]
fn the_end_of_the_input_answers_each_question_after_it() {
    let engine = engine();
    let bytes = |text: String| -> io::Result<&'static [u8]> { Ok(text.leak().as_bytes()) };
    for end in [Ok(&b""[..]), Err(io::Error::other("made-up"))] {
        let shown = format!("{end:?}");
        let is_link_kept = end.is_ok();
        let mut input = Chunks([bytes(link()), end, bytes(format!("{}\ny\n", link()))].into());
        let outcome = run_of(&engine, &["group", "join"], &mut input);
        let error = if is_link_kept { "ASB did not join the group." } else { "No join link." };
        assert_eq!((outcome.code, &*outcome.err), (1, &*format!("asb group: {error}")), "{shown}");
        assert_eq!(input.0.len(), 1, "{shown}: no read after the end");
        assert_eq!(posts(&engine), [], "{shown}");
    }
}

// So the late line end is the answer to the next question, and `y` is not.
#[test]
fn a_line_feed_that_comes_more_than_100_ms_after_a_return_is_a_line_end_of_its_own() {
    let mut input = SlowChunks(Chunks([Ok(&b"link\r"[..]), Ok(b"\ny\r\n")].into()));
    assert_eq!(answers_of(&mut input, 3), ["link", "", "y"]);
}

#[test]
fn a_long_input_with_no_line_end_is_no_link_and_an_input_with_no_end_ends_the_program() {
    let engine = engine();
    let outcome = run_with(&engine, &["group", "join"], &"x".repeat(20_000_000));
    assert_eq!(outcome, refused("asb group: This join link is not valid."));
    let mut command = Command::new(env!("CARGO_BIN_EXE_asb"));
    command.args(["group", "join"]).env_clear().envs(&engine.env).stdin(fs::File::open("/dev/zero").unwrap());
    let output = command.output().unwrap();
    assert_eq!((output.status.code(), &output.stdout[..]), (Some(1), &b"Paste the join link: "[..]));
    assert_eq!(output.stderr, b"RangeError: Invalid string length\n");
}

/// Reads the output of a program until it ends with this text.
fn wait_for(output: &mut impl Read, end: &str) {
    let mut text = Vec::new();
    while !text.ends_with(end.as_bytes()) {
        let mut byte = [0];
        assert_eq!(output.read(&mut byte).unwrap(), 1, "{}", String::from_utf8_lossy(&text));
        text.extend(byte);
    }
}

#[test]
fn join_waits_for_the_answers_of_a_person_when_another_program_made_stdin_nonblocking() {
    let engine = engine();
    let (reader, mut writer) = io::pipe().unwrap();
    fcntl_setfl(&reader, fcntl_getfl(&reader).unwrap() | OFlags::NONBLOCK).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_asb"));
    command.args(["group", "join"]).env_clear().envs(&engine.env).stdin(reader).stdout(Stdio::piped());
    let mut child = command.spawn().unwrap();
    drop(command);
    let mut output = child.stdout.take().unwrap();
    for (question, answer) in
        [("Paste the join link: ", link()), ("Does the other machine show this fingerprint? [y/N] ", "y".to_owned())]
    {
        wait_for(&mut output, question);
        // The program must find no text at its first read.
        std::thread::sleep(Duration::from_millis(100));
        writer.write_all(format!("{answer}\n").as_bytes()).unwrap();
    }
    wait_for(&mut output, "This machine joined the group of debian.\n");
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!(posts(&engine), [post("/api/group/join", json!({ "link": link(), "name": "" }))]);
}

#[test]
fn network_enable_and_disable_send_the_phone_settings_with_the_current_port() {
    let engine = engine();
    let status = "Network access is on, port 4630: 192.168.1.10 (lan).";
    assert_eq!(run(&engine, &["network", "status"]), ok(status));
    let json = run(&engine, &["network", "status", "--json"]).out;
    assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), phone());
    let choose = refused("asb network: Choose network addresses on this PC: 192.168.1.10, 10.147.0.1.");
    assert_eq!(run(&engine, &["network", "enable", "192.168.1.99"]), choose);
    assert_eq!(run(&engine, &["network", "enable", "10.147.0.1", "10.147.0.1"]), choose);
    assert_eq!(run(&engine, &["network", "enable", "192.168.1.10", "10.147.0.1"]), ok(status));
    assert_eq!(run(&engine, &["network", "disable"]), ok(status));
    let settings = |enabled: bool, addresses: &[&str]| {
        post("/api/phone/settings", json!({ "enabled": enabled, "bindAddresses": addresses, "port": 4630 }))
    };
    let expected = [settings(true, &["192.168.1.10", "10.147.0.1"]), settings(false, &["192.168.1.10"])];
    assert_eq!(posts(&engine), expected);
    engine.reply("GET /api/phone", 200, with(phone(), "enabled", json!(false)));
    let expected = "Network access is on for group machines only, port 4630: 192.168.1.10 (lan).";
    assert_eq!(run(&engine, &["network", "status"]), ok(expected));
}

#[test]
fn reset_identity_refuses_while_the_engine_runs_or_while_in_a_group_then_deletes_only_the_certificate_files() {
    let running = engine();
    running.reply("GET /api/service", 200, json!({ "service": true, "pid": std::process::id() }));
    let reset = ["group", "reset-identity"];
    assert_eq!(run(&running, &reset), refused("asb group: Stop ASB first: asb engine stop."));

    let engine = engine();
    let home = engine.env["HOME"].clone();
    let tls = phone_tls_dir(&engine.env, Platform::CURRENT, &home);
    let group = group_path(&engine.env, Platform::CURRENT, &home);
    fs::create_dir_all(&tls).unwrap();
    for name in ["key.pem", "cert.pem", "other.txt"] {
        fs::write(format!("{tls}/{name}"), "x").unwrap();
    }
    fs::write(&group, "{}").unwrap();
    assert_eq!(run(&engine, &reset), refused("asb group: Leave the group first: asb group leave."));
    fs::remove_file(&group).unwrap();
    // A second time has nothing to delete, which is no error.
    for _ in 0..2 {
        assert_eq!(run(&engine, &reset), ok("Identity reset. Paired phones must pair again."));
    }
    assert_eq!(read_dir_sorted(&tls).unwrap(), ["other.txt"]);
    // Without a runtime file, the other commands say how to start ASB.
    fs::remove_file(engine.home.path().join("runtime/asb/service.json")).unwrap();
    let expected = refused("asb group: ASB is not running. Start it: asb engine start.");
    assert_eq!(run(&engine, &["group", "status"]), expected);
}

/// The exit code, stdout, and stderr of the `asb` program.
pub fn run_program(engine: &Engine, args: &[&str], locale: &[(&str, &str)], input: &str) -> (i32, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_asb"));
    command.args(args).env_clear().envs(&engine.env).envs(locale.iter().copied());
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // The program can end before it reads its input.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = child.wait_with_output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (output.status.code().unwrap(), text(output.stdout), text(output.stderr))
}

#[test]
fn the_asb_program_runs_group_network_phone_and_doctor() {
    let engine = engine();
    for area in ["group", "network", "phone"] {
        let (code, out, err) = run_program(&engine, &[area, "status", "--json"], &[], "");
        assert_eq!((code, err.as_str()), (0, ""));
        assert!(serde_json::from_str::<Value>(&out).unwrap().is_object());
        let (code, out, err) = run_program(&engine, &[area], &[], "");
        assert_eq!((code, out.as_str()), (2, ""));
        assert!(err.starts_with("Usage: "));
    }
    let (code, out, err) = run_program(&engine, &["doctor", "--yaml"], &[], "");
    assert_eq!((code, out.as_str(), err.as_str()), (2, "", "Usage: asb doctor [--json]\n"));
}

#[test]
fn asb_phone_status_pair_and_remove_use_the_phone_routes_and_refuse_an_unclear_name() {
    let engine = engine();
    // Noon in UTC, so that the day is the same in each time zone of a person.
    let day = |day: i64| 1_790_856_000_000 + day * 86_400_000;
    let device = |id: &str, name: &str, created: i64, seen: i64| json!({ "id": id, "name": name, "createdAtMs": created, "lastSeenAtMs": seen });
    let devices = json!([
        device("0123456789ab", "Pixel", day(0), 0),
        device("aaaaaaaaaaaa", "Tablet", day(1), day(2)),
        device("bbbbbbbbbbbb", "tablet", day(3), 0)
    ]);
    engine.reply("GET /api/phone", 200, with(phone(), "devices", devices.clone()));
    engine.reply("POST /api/phone/pairing", 200, json!({ "uri": "asb://pair?v=2&c=synthetic", "expiresAtMs": day(1) }));
    for id in ["0123456789ab", "bbbbbbbbbbbb"] {
        engine.reply(&format!("POST /api/phone/devices/{id}/revoke"), 200, phone());
    }
    let status = run(&engine, &["phone", "status"]);
    let lines: Vec<&str> = status.out.split('\n').collect();
    let expected = [
        "Network access is on, port 4630: 192.168.1.10 (lan).",
        "Paired phones:",
        "  Pixel (0123456789ab): paired 10/1/2026, last seen never",
    ];
    assert_eq!((status.code, &lines[..3]), (0, &expected[..]));
    assert!(lines[3].starts_with("  Tablet (aaaaaaaaaaaa): paired 10/2/2026, last seen 10/3/2026, "), "{}", lines[3]);
    assert_eq!(lines[4], "  tablet (bbbbbbbbbbbb): paired 10/4/2026, last seen never");
    let json = run(&engine, &["phone", "status", "--json"]).out;
    assert_eq!(serde_json::from_str::<Value>(&json).unwrap()["devices"], devices);
    // `new Date(null)` is the start of 1970.
    let old = json!([{ "id": "0123456789ab", "name": "Pixel", "createdAtMs": null }]);
    engine.reply("GET /api/phone", 200, with(phone(), "devices", old));
    assert!(!run(&engine, &["phone", "status"]).out.contains("Invalid Date"));
    engine.reply("GET /api/phone", 200, with(phone(), "devices", devices.clone()));
    let pair = run(&engine, &["phone", "pair"]).out;
    assert!(pair.starts_with("Pairing link: asb://pair?v=2&c=synthetic\nThe link works one time until "));
    assert!(pair.ends_with(".\nScan it as a QR code or paste it in the ASB app on the phone."));
    let remove = |name: &str| run(&engine, &["phone", "remove", name]);
    let remove_id = |id: &str| run(&engine, &["phone", "remove", "--id", id]);
    assert_eq!(remove("PIXEL"), ok("Pixel was removed."));
    let expected =
        "asb phone: More than one phone is named Tablet: aaaaaaaaaaaa, bbbbbbbbbbbb. Use asb phone remove --id <id>.";
    assert_eq!(remove("Tablet"), refused(expected));
    assert_eq!(remove_id("bbbbbbbbbbbb"), ok("tablet was removed."));
    assert_eq!(remove("Watch"), refused("asb phone: No phone named Watch is paired."));
    assert_eq!(remove_id("cccccccccccc"), refused("asb phone: No phone with the ID cccccccccccc is paired."));
    let expected = [
        post("/api/phone/pairing", json!({})),
        post("/api/phone/devices/0123456789ab/revoke", json!({})),
        post("/api/phone/devices/bbbbbbbbbbbb/revoke", json!({})),
    ];
    assert_eq!(posts(&engine), expected);
}
