//! `test/asb-agent.test.mjs` and the command line test of `test/agent-open-session.test.mjs`.

use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::symlink;
use std::process::Child;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use asb_core::process::process_start;

use super::*;

const SESSION: &str = "22222222-2222-4222-8222-222222222222";

#[test]
fn agent_status_authenticates_the_desktop_and_the_service_instance() {
    for mode in ["desktop", "service"] {
        let home = Home::new(mode);
        let instance = &home.json(0, &["status"])["instance"];
        assert_eq!((&instance["mode"], &instance["pid"]), (&json!(mode), &json!(std::process::id())));
        assert_eq!(instance["sourcesPath"], home.engine.registry.config_path());
        assert!(home.run(&["status"]).stdout.contains(&format!("{mode}, PID {}", std::process::id())));
    }
}

fn source_of(home: &Home) -> Value {
    json!({ "provider": "codex", "label": "Test profile", "dataDir": home.path("profile"), "launcher": home.path("bin/chatgpt-test"),
        "enabled": true, "color": "#A28CAA", "showMarker": false })
}

fn with(value: &Value, key: &str, field: impl Into<Value>) -> Value {
    let mut value = value.clone();
    value[key] = field.into();
    value
}

#[test]
fn agent_source_commands_preserve_partial_fields_and_repeat_without_duplicate_writes() {
    let home = Home::new("desktop");
    let list = home.json(0, &["sources", "list"]);
    let providers: Vec<_> = list["sources"].as_array().unwrap().iter().map(|source| &source["provider"]).collect();
    assert_eq!(providers, ["codex", "claude-desktop-code", "opencode", "antigravity", "pi", "mcode"]);
    let source = source_of(&home);
    let input = home.input(&source);
    let added = home.json(0, &["sources", "add", "--file", &input]);
    assert_eq!(added["changed"], true);
    let verified = |reply: &Value, part: &str| reply["verification"][part]["status"].clone();
    assert_eq!(
        [verified(&added, "saved"), verified(&added, "backend"), verified(&added, "ui")],
        ["verified", "verified", "not-open"]
    );
    assert_eq!(lock(&home.engine.posts)[0].revision, Some(format!("\"{}\"", list["revision"].as_str().unwrap())));
    let id = added["source"]["id"].as_str().unwrap();
    symlink(home.path("profile"), home.path("alias")).unwrap();
    let same = with(&source, "dataDir", home.path("alias")).to_string();
    let repeated = home.run_with(&["sources", "add", "--file", "-", "--json"], &[], same.as_bytes());
    assert_eq!((repeated.code, &repeated.json()["changed"]), (0, &json!(false)));
    home.input(&with(&source, "label", "Other label"));
    let duplicate = home.json(1, &["sources", "add", "--file", &input]);
    assert_eq!(duplicate["error"]["code"], "source_exists");
    assert!(duplicate["error"]["message"].as_str().unwrap().contains(&format!("sources update {id}")));
    assert_eq!(home.post_count(), 1);
    home.input(&json!({ "enabled": false }));
    let updated = home.json(0, &["sources", "update", id, "--file", &input]);
    let expected = with(&source, "enabled", false);
    for field in ["enabled", "provider", "label", "dataDir", "launcher", "showMarker"] {
        assert_eq!(updated["source"][field], expected[field], "{field}");
    }
    assert_eq!(updated["source"]["color"], "#a28caa");
    assert_eq!(home.json(0, &["sources", "get", id])["source"]["label"], source["label"]);
    assert_eq!(home.json(0, &["sources", "update", id, "--file", &input])["changed"], false);
    assert_eq!(home.post_count(), 2);
    assert_eq!(home.json(0, &["sources", "remove", id])["changed"], true);
    assert_eq!(home.json(0, &["sources", "remove", id])["changed"], false);
    assert_eq!(home.post_count(), 3);
    assert_eq!(home.json(1, &["sources", "get", id])["error"]["code"], "source_not_found");
    assert_eq!(home.engine.registry.read().len(), 6);
}

#[test]
fn agent_repeats_add_for_a_missing_source_folder_without_duplicate_writes() {
    let home = Home::new("desktop");
    let folder = home.path("missing-profile");
    let source = with(&source_of(&home), "label", "Missing profile");
    let input = home.input(&with(&source, "dataDir", format!("{folder}/")));
    let added = home.json(0, &["sources", "add", "--file", &input]);
    assert_eq!((&added["changed"], &added["source"]["dataDir"]), (&json!(true), &json!(folder)));
    for suffix in ["/", "/."] {
        home.input(&with(&source, "dataDir", format!("{folder}{suffix}")));
        let repeated = home.json(0, &["sources", "add", "--file", &input]);
        assert_eq!((&repeated["changed"], &repeated["source"]["id"]), (&json!(false), &added["source"]["id"]));
        assert_eq!(home.post_count(), 1);
    }
}

#[test]
fn agent_changes_an_additional_claude_source_to_codex_without_its_transcript_folder() {
    let home = Home::new("desktop");
    let source = with(&source_of(&home), "provider", "claude-desktop-code");
    let source = with(&with(&source, "projectsDir", home.path("projects")), "color", "#123456");
    let input = home.input(&source);
    let added = home.json(0, &["sources", "add", "--file", &input]);
    let id = added["source"]["id"].as_str().unwrap();
    let launcher = home.write("bin/codex-test", "#!/bin/sh\nexit 0\n");
    chmod(&launcher, 0o755);
    let change = json!({ "provider": "codex", "dataDir": home.path("codex-profile"), "launcher": launcher });
    home.input(&with(&change, "projectsDir", home.path("projects")));
    assert_eq!(home.json(1, &["sources", "update", id, "--file", &input])["error"]["code"], "invalid_source");
    assert_eq!(home.engine.source(id)["provider"], source["provider"]);
    home.input(&change);
    let updated = home.json(0, &["sources", "update", id, "--file", &input]);
    assert_eq!(updated["changed"], true);
    for part in ["saved", "backend"] {
        assert_eq!(updated["verification"][part]["status"], "verified");
    }
    for result in [&updated["source"], &home.engine.source(id)] {
        assert_eq!((&result["id"], result.get("projectsDir")), (&json!(id), None));
        for field in ["provider", "dataDir", "launcher"] {
            assert_eq!(result[field], change[field]);
        }
        for field in ["label", "enabled", "color", "showMarker"] {
            assert_eq!(result[field], source[field]);
        }
    }
}

#[test]
fn agent_rejects_unsafe_or_stale_discovery_without_changing_source_files() {
    let home = Home::new("desktop");
    let runtime = &home.runtime;
    let unsafe_texts = [
        with(runtime, "pid", std::process::id() + 1).to_string(),
        with(runtime, "sourceToken", "b".repeat(64)).to_string(),
        with(runtime, "unexpected", true).to_string(),
        "x".repeat(5000),
        "{".to_owned(),
    ];
    for text in unsafe_texts {
        home.write_runtime(&text);
        home.json(1, &["status"]);
    }
    home.write_runtime(&runtime.to_string());
    chmod(home.path("run/asb/service.json"), 0o644);
    assert_eq!(home.json(1, &["sources", "list"])["error"]["code"], "instance_unavailable");
    assert_eq!(home.post_count(), 0);
    assert!(!Path::new(home.engine.registry.config_path()).exists());
}

#[test]
fn agent_rejects_strict_command_and_input_errors_before_source_writes() {
    let home = Home::new("desktop");
    let input = home.path("source.json");
    let wrong: [&[&str]; 8] = [
        &[],
        &["status", "--file", "x"],
        &["status", "--json", "--json"],
        &["sources", "get"],
        &["sources", "remove", "../bad"],
        &["sources", "add"],
        &["sources", "add", "--file", &input, "extra"],
        &["sources", "update", "codex", "--file"],
    ];
    for args in wrong {
        assert_eq!(home.json(2, args)["error"]["code"], "usage", "{args:?}");
    }
    let values = [
        r#"{"id":"codex","label":"Changed"}"#,
        r#"{"builtin":false}"#,
        r#"{"sourceToken":"secret"}"#,
        "{}",
        "[]",
        "null",
        "{",
        &"x".repeat(65 * 1024),
    ];
    for text in values {
        home.write("source.json", text);
        for args in [["sources", "update", "codex", "--file", &input].as_slice(), &["sources", "add", "--file", &input]]
        {
            assert_eq!(home.json(1, args)["error"]["code"], "invalid_input", "{args:?}");
        }
        let piped = home.run_with(&["sources", "update", "codex", "--file", "-", "--json"], &[], text.as_bytes());
        assert_eq!((piped.code, &*piped.error_code()), (1, "invalid_input"));
    }
    assert_eq!(home.post_count(), 0);
    assert!(!Path::new(home.engine.registry.config_path()).exists());
}

/// A regular file that opens, but its first byte cannot be read (EIO).
const REFUSED_READ: &str = "/proc/self/mem";

/// A reader of a pipe without a writer waits for ever; `/dev/null` has no end of its size.
#[test]
fn an_input_that_is_no_file_is_refused_at_once() {
    let home = Home::new("desktop");
    let pipe = home.path("pipe");
    assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    let start = Instant::now();
    let (irregular, unreadable) = ("The source JSON path must be a regular file.", "Cannot read the source JSON file.");
    let files = [
        (&*pipe, irregular),
        ("/dev/null", irregular),
        (&home.path("profile"), irregular),
        ("none.json", unreadable),
        (REFUSED_READ, unreadable),
    ];
    for (file, message) in files {
        let error = &home.json(1, &["sources", "add", "--file", file])["error"];
        assert_eq!(*error, json!({ "code": "invalid_input", "message": message }), "{file}");
    }
    assert!(start.elapsed() < Duration::from_secs(5));
}

/// Node.js gives an empty input for a folder, and an error for a stdin that is open only for writing.
#[test]
fn a_folder_as_stdin_is_empty_and_a_stdin_only_for_writing_cannot_be_read() {
    let home = Home::new("desktop");
    let folder = fs::File::open(home.path("profile")).unwrap();
    let written = fs::File::create(home.path("written")).unwrap();
    let (_reader, pipe) = std::io::pipe().unwrap();
    let refused = fs::File::open(REFUSED_READ).unwrap();
    let inputs: [(Stdio, &str); 4] = [
        (folder.into(), "The source file must contain one JSON object."),
        (written.into(), "Cannot read the source JSON file."),
        (pipe.into(), "Cannot read the source JSON file."),
        (refused.into(), "Cannot read the source JSON file."),
    ];
    for (stdin, message) in inputs {
        let mut command = Command::new(PROGRAM);
        command.args(["agent", "sources", "add", "--file", "-", "--json"]).env_clear().envs(&home.env);
        let output = command.stdin(stdin).output().unwrap();
        let reply: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(reply["error"], json!({ "code": "invalid_input", "message": message }));
    }
}

/// The controlling side of a new terminal and its other side. No program that starts at the same time gets them.
#[allow(unsafe_code)]
fn terminal() -> (fs::File, OwnedFd) {
    let control = fs::File::options().read(true).write(true).open("/dev/ptmx").unwrap();
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    // The number is of a new file that nothing else has.
    unsafe {
        assert_eq!(libc::unlockpt(control.as_raw_fd()), 0);
        let side = libc::ioctl(control.as_raw_fd(), libc::TIOCGPTPEER, flags);
        assert!(side >= 0, "{}", std::io::Error::last_os_error());
        (control, OwnedFd::from_raw_fd(side))
    }
}

/// A read that waits gets EIO when the other side closes; Node.js takes this as the end. The controlling side of a terminal keeps the error, also in
/// Node.js.
#[test]
fn a_terminal_whose_other_side_closes_is_the_end_of_the_input() {
    let home = Home::new("desktop");
    let start = |stdin: Stdio| {
        let mut command = Command::new(PROGRAM);
        command.args(["agent", "sources", "add", "--file", "-", "--json"]).env_clear().envs(&home.env);
        command.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    };
    let refused = |child: Child, message: &str| {
        let output = child.wait_with_output().unwrap();
        let reply: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(reply["error"], json!({ "code": "invalid_input", "message": message }));
    };
    let (control, side) = terminal();
    let child = start(side.into());
    // The program waits in its read.
    let place = format!("/proc/{}/wchan", child.id());
    let end = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(&place).unwrap().contains("wait_woken") && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(control);
    refused(child, "The source file must contain one JSON object.");
    let (control, side) = terminal();
    drop(side);
    refused(start(control.into()), "Cannot read the source JSON file.");
}

#[test]
fn agent_selects_sources_by_id_or_name_and_rejects_ambiguous_names() {
    let home = Home::new("desktop");
    let source = json!({ "provider": "codex", "label": "Work Profile", "dataDir": home.path("profile"), "launcher": home.path("bin/chatgpt-test") });
    let input = home.input(&source);
    let added = home.json(0, &["sources", "add", "--file", &input]);
    let id = added["source"]["id"].as_str().unwrap();
    assert_eq!(added["source"]["name"], "work-profile");
    assert_eq!(home.json(0, &["sources", "get", "work-profile"])["source"]["id"], id);
    let row = format!("{id}\twork-profile\tcodex\tenabled\tWork Profile\t");
    assert!(home.run(&["sources", "list"]).stdout.lines().any(|line| line.starts_with(&row)));
    home.input(&json!({ "color": "#123456" }));
    home.json(0, &["sources", "update", "work-profile", "--file", &input]);
    assert_eq!(home.engine.source(id)["color"], "#123456");
    home.json(0, &["sources", "remove", "work-profile"]);
    assert_eq!(lock(&home.engine.posts).last().unwrap().route, format!("/api/sources/{id}/remove"));
    assert_eq!(home.engine.source(id), Value::Null);
    // Settings saved before names existed can hold the same label twice, or a label that names the ID of another source.
    let old = |id: &str, label: &str| json!({ "id": id, "provider": "codex", "label": label, "dataDir": home.path(id), "launcher": home.path("bin/chatgpt-test"), "enabled": true });
    let mut sources: Vec<_> = home.engine.registry.read().iter().map(|source| source.to_json().to_value()).collect();
    sources.retain(|source| source["provider"] != "mcode");
    for source in &mut sources {
        source.as_object_mut().unwrap().shift_remove("builtin");
    }
    sources.extend([old("codex-a", "Same"), old("codex-b", "Same"), old("codex-c", "Claude Desktop Code")]);
    write_json(home.engine.registry.config_path(), &json!({ "version": 1, "sources": sources }));
    let exact = home.json(0, &["sources", "get", "claude-desktop-code"]);
    assert_eq!(exact["source"]["provider"], "claude-desktop-code");
    let before = home.post_count();
    let ambiguous: [&[&str]; 3] = [&["get", "same"], &["remove", "same"], &["update", "same", "--file", &input]];
    for args in ambiguous {
        let error = json!({ "code": "source_ambiguous", "message": "More than one app source uses the name same. Use its id." });
        assert_eq!(home.json(1, &[&["sources"], args].concat())["error"], error);
    }
    assert_eq!(home.post_count(), before);
}

/// Processes with their own environments.
#[derive(Default)]
struct Processes(Mutex<Vec<Child>>);

impl Processes {
    /// The process ID and the start time.
    fn start(&self, env: &[(&str, &str)]) -> (u32, String) {
        let mut command = Command::new("/usr/bin/sleep");
        command.arg("60").env_clear().env("asb-env-sentinel-7f3a", "asb-env-sentinel-7f3a").envs(env.iter().copied());
        let child = command.spawn().unwrap();
        let id = child.id();
        lock(&self.0).push(child);
        (id, process_start(id).unwrap())
    }
}

impl Drop for Processes {
    fn drop(&mut self) {
        for child in self.0.get_mut().unwrap() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }
}

#[test]
fn agent_peers_lists_live_claude_registry_agents_by_app_instance_without_other_environment_values() {
    let home = Home::new("desktop");
    for folder in [".codex", ".codex-personal", ".codex-other"] {
        home.write(&format!("{folder}/config.toml"), "");
    }
    for folder in [".claude/sessions", "claude-proxy", "elsewhere", "claude-proxy-app"] {
        fs::create_dir_all(home.path(folder)).unwrap();
    }
    symlink("../.claude/sessions", home.path("claude-proxy/sessions")).unwrap();
    let missing_home = home.path("missing-home");
    let added = |id: &str, label: &str, folder: &str| json!({ "id": id, "provider": "codex", "label": label, "dataDir": home.path(folder), "launcher": home.path("bin/chatgpt-test"), "enabled": true });
    let proxy = with(&added("claude-proxy", "Claude Proxy", "claude-proxy-app"), "provider", "claude-desktop-code");
    let additions = [
        added("codex-personal", "ChatGPT Personal", ".codex-personal"),
        added("codex-missing", "Missing Home", "missing-home"),
        with(&proxy, "projectsDir", home.path("claude-proxy/projects")),
    ];
    // Full settings from before mcode support stay valid and do not gain its fixed source.
    let mut sources: Vec<_> = home.engine.registry.read().iter().map(|source| source.to_json().to_value()).collect();
    sources.retain(|source| source["provider"] != "mcode");
    sources.extend(additions);
    fs::create_dir_all(home.path("config/asb")).unwrap();
    write_json(home.engine.registry.config_path(), &json!({ "version": 1, "sources": sources }));
    let processes = Processes::default();
    let record = |process: &(u32, String), fields: Value| {
        let mut record = json!({ "pid": process.0, "procStart": process.1, "sessionId": format!("id-{}", process.0), "cwd": home.path("work"),
            "status": "idle", "kind": "interactive", "peerToken": "asb-auth-sentinel-9c1d", "messagingSocketPath": home.path("s.sock") });
        record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        home.write(&format!(".claude/sessions/{}.json", process.0), &record.to_string());
        process.0
    };
    let cli = |name: &str| json!({ "name": name, "entrypoint": "cli" });
    let codex = |name: &str| json!({ "name": name, "entrypoint": "codex-asb-bridge" });
    let (proxy, elsewhere, personal) =
        (home.path("claude-proxy"), home.path("elsewhere"), home.path(".codex-personal"));
    let default =
        json!({ "name": "dup-name", "entrypoint": "claude-desktop", "cwd": format!("{}\nnext", home.path("work")) });
    let default = record(&processes.start(&[]), default);
    let proxy = record(&processes.start(&[("CLAUDE_CONFIG_DIR", &proxy)]), cli("dup-name"));
    let codex_default = record(&processes.start(&[("CLAUDE_CONFIG_DIR", "unused-relative")]), codex("codex-task"));
    let personal = record(&processes.start(&[("CODEX_HOME", &personal)]), codex("codex-personal-task"));
    let stray = record(&processes.start(&[("CLAUDE_CONFIG_DIR", &elsewhere)]), cli("stray"));
    let lost = record(&processes.start(&[("CODEX_HOME", &missing_home)]), codex("lost-task"));
    let relative = record(&processes.start(&[("CLAUDE_CONFIG_DIR", "relative-home")]), cli("relative"));
    record(&processes.start(&[]), json!({ "name": "restarted", "procStart": "1" }));
    let dead = {
        let short_lived = Processes::default();
        short_lived.start(&[])
    };
    record(&dead, json!({ "name": "dead" }));
    home.write(
        &format!(".claude/sessions/{default}.{}.key", "a".repeat(64)),
        r#"{"peerToken":"asb-auth-sentinel-9c1d"}"#,
    );
    let reply = home.json(0, &["peers"]);
    assert!(!reply.to_string().contains("sentinel"));
    let peers = reply["peers"].as_array().unwrap();
    let shown: Vec<_> = peers.iter().map(|peer| json!([peer["address"], peer["pid"], peer["duplicate"]])).collect();
    let expected = [
        json!(["chatgpt-personal/codex-personal-task", personal, false]),
        json!(["claude-desktop-code/dup-name", default, true]),
        json!(["claude-proxy/dup-name", proxy, true]),
        json!(["codex/codex-task", codex_default, false]),
        json!(["missing-home/lost-task", lost, false]),
        json!(["unknown/relative", relative, false]),
        json!(["unknown/stray", stray, false]),
    ];
    assert_eq!(shown, expected);
    let peer = json!({ "instance": "codex", "name": "codex-task", "address": "codex/codex-task", "sessionId": format!("id-{codex_default}"),
        "pid": codex_default, "status": "idle", "cwd": home.path("work"), "kind": "interactive", "entrypoint": "codex-asb-bridge", "duplicate": false });
    // The order of the fields counts.
    assert_eq!(peers[3].to_string(), peer.to_string());
    let other = home.path(".codex-other");
    let not_in_asb = [
        json!({ "provider": "claude-desktop-code", "home": elsewhere }),
        json!({ "provider": "codex", "home": other }),
    ];
    assert_eq!(reply["notInAsb"], json!(not_in_asb));
    let human = home.run(&["peers"]);
    let lines: Vec<_> = human.stdout.lines().collect();
    assert_eq!((human.code, lines.len()), (0, 10));
    let row =
        format!("claude-desktop-code/dup-name\tidle\tpid {default}\t{}\\x0anext\tduplicate name", home.path("work"));
    assert_eq!(lines[1], row);
    let last = ["Not in ASB:".to_owned(), format!("  claude-desktop-code\t{elsewhere}"), format!("  codex\t{other}")];
    assert_eq!(lines[7..], last);
}

#[test]
fn agent_reports_a_revision_conflict_without_overwriting_a_concurrent_edit() {
    let home = Home::with(
        "desktop",
        Box::new(|engine, asked| {
            if asked.is_post("/api/sources") {
                engine.change("codex", "label", "Concurrent edit".into());
            }
            engine.reply(asked)
        }),
    );
    let input = home.input(&json!({ "label": "CLI edit" }));
    let reply = home.json(1, &["sources", "update", "codex", "--file", &input]);
    assert_eq!(reply["error"]["code"], "revision_conflict");
    assert_eq!(home.engine.source("codex")["label"], "Concurrent edit");
    assert_eq!(home.post_count(), 1);
}

#[test]
fn agent_verifies_its_own_write_revision_when_another_client_saves_during_the_dashboard_scan() {
    let home = Home::with(
        "desktop",
        Box::new(|engine, asked| {
            let (status, reply) = engine.reply(asked);
            if !asked.is_post("/api/sources") {
                return (status, reply);
            }
            engine.change("codex", "label", "Second".into());
            let mut after_scan = engine.sources();
            after_scan["savedRevision"] = reply["savedRevision"].clone();
            (status, after_scan)
        }),
    );
    let input = home.input(&json!({ "label": "First" }));
    let reply = home.json(1, &["sources", "update", "codex", "--file", &input]);
    let last = home.engine.revision();
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["verification"]["saved"], json!({ "status": "changed-after-write", "revision": last }));
    assert_ne!(reply["revision"], last);
    assert_eq!(home.engine.source("codex")["label"], "Second");
}

/// The states of a source change, with the UI report that the board sends after it.
fn ui_state(before: Value, after: Option<Value>) -> Value {
    let home = Home::with(
        "desktop",
        Box::new(move |engine, asked| {
            let reply = engine.reply(asked);
            if let Some(after) = after.clone().filter(|_| asked.is_post("/api/sources")) {
                engine.report_ui(after);
            }
            reply
        }),
    );
    home.engine.report_ui(before);
    let input = home.input(&json!({ "showMarker": false }));
    let mut verification = home.json(0, &["sources", "update", "codex", "--file", &input])["verification"].clone();
    for part in ["saved", "backend"] {
        assert_eq!(verification[part]["status"], "verified");
    }
    verification["ui"].take()
}

#[test]
fn agent_reports_saved_and_backend_evidence_separately_from_current_ui_reports() {
    assert_eq!(ui_state(json!({}), Some(json!({})))["status"], "verified");
}

/// A dirty editor must not count as visual confirmation.
#[test]
fn an_old_ui_report_of_a_dirty_board_leaves_the_ui_pending() {
    let start = Instant::now();
    let ui = ui_state(json!({ "dirty": true }), None);
    assert_eq!((&ui["status"], &ui["clients"][0]["dirty"]), (&json!("pending"), &json!(true)));
    assert!(start.elapsed() >= Duration::from_millis(2_400));
}

#[test]
fn an_old_ui_report_with_another_revision_leaves_the_ui_pending() {
    let old = json!({ "sourcesRevision": "0".repeat(64), "profilesRevision": "0".repeat(64) });
    assert_eq!(ui_state(old, None)["status"], "pending");
}

#[test]
fn agent_waits_for_a_current_dirty_ui_report_after_a_source_write() {
    let (is_saved, polls) = (Mutex::new(false), Arc::new(AtomicU32::new(0)));
    let asked_polls = polls.clone();
    let home = Home::with(
        "desktop",
        Box::new(move |engine, asked| {
            let reply = engine.reply(asked);
            *lock(&is_saved) |= asked.is_post("/api/sources");
            let is_poll = *lock(&is_saved) && asked.route == "/api/agent/status";
            if is_poll && asked_polls.fetch_add(1, Ordering::Relaxed) == 1 {
                engine.report_ui(json!({ "dirty": true }));
            }
            reply
        }),
    );
    home.engine.report_ui(json!({ "dirty": true }));
    let input = home.input(&json!({ "showMarker": false }));
    let reply = home.json(0, &["sources", "update", "codex", "--file", &input]);
    assert!(polls.load(Ordering::Relaxed) >= 3, "The command must wait for a current UI report.");
    let ui = &reply["verification"]["ui"];
    assert_eq!(ui["status"], "dirty");
    let client = &ui["clients"][0];
    assert_eq!(client["dirty"], true);
    assert_eq!((&client["sourcesRevision"], &client["profilesRevision"]), (&reply["revision"], &reply["revision"]));
}

/// A home whose engine gives this reply to a session request.
fn session_home(reply: impl Fn(&Asked) -> (u16, Value) + Send + Sync + 'static) -> Home {
    Home::with(
        "service",
        Box::new(move |engine, asked| if asked.method == "POST" { reply(asked) } else { engine.reply(asked) }),
    )
}

fn bodies(home: &Home) -> Vec<Value> {
    lock(&home.engine.posts).iter().map(|asked| asked.body.clone()).collect()
}

#[test]
fn agent_resolve_session_parses_its_arguments_sends_the_request_body_and_fails_with_the_stable_code() {
    let scope = "cd".repeat(16);
    let reference = format!("asb:1/0123456789abcdef/codex/{scope}/codex:{SESSION}");
    let compact = asb_core::references::parse_reference(&reference).unwrap().compact();
    let identity = json!({ "reference": reference, "machineId": "0123456789abcdef", "sourceId": "codex", "scopeTag": scope, "type": "codex", "appId": SESSION });
    let found = move |form: &str| {
        json!({ "apiVersion": 1, "ok": true, "form": form, "identity": identity,
            "display": { "machineName": "synthetic-pc", "sourceName": "codex", "providerLabel": "Codex" }, "location": "local", "availability": "found" })
    };
    let reply = found("full");
    let home = session_home(move |asked| {
        assert_eq!(asked.route, "/api/agent/resolve-session");
        let refused = |code: &str, message: &str| {
            (200, json!({ "apiVersion": 1, "ok": false, "code": code, "message": message }))
        };
        let is_other_source = asked.body["sourceId"] == "opencode";
        match asked.body["reference"].as_str().unwrap() {
            _ if is_other_source => {
                refused("scope-mismatch", "The --source value is not the source in this full reference.")
            }
            "not a reference" => refused("invalid-reference", "This is not a valid session reference."),
            short if short.starts_with("codex/") => (200, found("short")),
            _ => (200, found("full")),
        }
    });
    let env = ("CLAUDE_CONFIG_DIR", &*home.path("claude-code"));
    let run = |args: &[&str]| home.run_with(&[&["resolve-session"], args].concat(), &[env], b"");
    let reference = &*reference;
    let wrong: [&[&str]; 8] = [
        &[],
        &["--source", "codex"],
        &[reference, "--source"],
        &[reference, "--source", "Bad"],
        &[reference, "--source", "codex", "x"],
        &[reference, "--other", "codex"],
        &[reference, reference],
        &["--json", "--json", reference],
    ];
    for args in wrong {
        let output = run(&[args, &["--json"]].concat());
        assert_eq!((output.code, &*output.error_code()), (2, "usage"), "{args:?}");
    }
    assert_eq!(home.post_count(), 0);
    let mut expected = reply;
    expected["compactReference"] = json!(compact);
    expected["command"] = json!("resolve-session");
    assert_eq!(run(&[reference, "--json"]).json(), expected);
    let shown = |form: &str| {
        let text = format!(
            "Session reference ({form}): found.\nShort reference: {compact}\nReference: {reference}\nMachine: synthetic-pc. Source: codex. App: Codex.\n\
             Location: local.\nSend name: none (the session is not open here, or its name is not unique)\n"
        );
        Output::new(0, &text, "")
    };
    let short = format!("codex/{SESSION}");
    assert_eq!(run(&[&compact]), shown("full"));
    assert_eq!(run(&[&short, "--source", "codex"]), shown("short"));
    let mismatch = run(&[reference, "--source", "opencode", "--json"]);
    let error =
        json!({ "code": "scope-mismatch", "message": "The --source value is not the source in this full reference." });
    let expected = json!({ "ok": false, "command": "resolve-session", "error": error });
    assert_eq!((mismatch.code, mismatch.json()), (1, expected));
    assert_eq!(run(&["not a reference"]), Output::new(1, "", "ASB agent: This is not a valid session reference.\n"));
    let config = home.path("claude-code");
    let sent = [
        json!({ "reference": reference, "configDir": config }),
        json!({ "reference": compact, "configDir": config }),
        json!({ "reference": short, "sourceId": "codex", "configDir": config }),
        json!({ "reference": reference, "sourceId": "opencode", "configDir": config }),
        json!({ "reference": "not a reference", "configDir": config }),
    ];
    assert_eq!(bodies(&home), sent);
}

#[test]
fn send_name_t4_the_command_sends_the_canonical_caller_config_and_validates_engine_names() {
    let name = Arc::new(Mutex::new(json!("sample")));
    let engine_name = name.clone();
    let home = session_home(move |_| {
        let mut reply = json!({ "apiVersion": 1, "ok": true, "form": "short", "availability": "found" });
        if *lock(&engine_name) != Value::Null {
            reply["sendName"] = lock(&engine_name).clone();
        }
        (200, reply)
    });
    let config = home.path("registry");
    fs::create_dir(&config).unwrap();
    symlink(&config, home.path("registry-link")).unwrap();
    let reference = "codex/11111111-1111-4111-8111-111111111111";
    let run = |config: &str| {
        let output = home.run_with(&["resolve-session", reference, "--json"], &[("CLAUDE_CONFIG_DIR", config)], b"");
        assert_eq!(output.code, 0, "{output:?}");
        output.json()
    };
    assert_eq!(run(&home.path("registry-link"))["sendName"], "sample");
    assert_eq!(bodies(&home), [json!({ "reference": reference, "configDir": config })]);
    assert!(home.run(&["resolve-session", reference]).stdout.contains("Send name: sample\n"));
    let missing = home.path("not-created");
    for (folder, expected) in [("", &home.path(".claude")), ("relative", &home.path(".claude")), (&missing, &missing)] {
        run(folder);
        assert_eq!(bodies(&home).last().unwrap()["configDir"], **expected);
    }
    *lock(&name) = json!("测试");
    assert_eq!(run("")["sendName"], "测试");
    let long = "x".repeat(257);
    let wrong = [
        json!(""),
        json!(42),
        json!("bad\u{2028}name"),
        json!("bad\u{200b}name"),
        json!(long),
        json!("bad\nname"),
        json!("bad\u{7f}name"),
        json!("bad\u{85}name"),
    ];
    for wrong in wrong {
        *lock(&name) = wrong;
        assert_eq!(run("").get("sendName"), None);
    }
    *lock(&name) = Value::Null;
    let none = "Send name: none (the session is not open here, or its name is not unique)\n";
    assert!(home.run(&["resolve-session", reference]).stdout.contains(none));
}

/// `test/agent-open-session.test.mjs` 139
#[test]
fn open_session_has_its_last_lines_exit_codes_wait_validation_and_the_first_send_name() {
    let (reply, polls) = (Arc::new(Mutex::new(json!({}))), Arc::new(AtomicU32::new(0)));
    let (engine_reply, engine_polls) = (reply.clone(), polls.clone());
    let home = session_home(move |asked| {
        let mut value = json!({ "apiVersion": 1, "ok": true });
        let fields = if asked.route == "/api/agent/open-session" {
            value["command"] = json!("open-session");
            lock(&engine_reply).clone()
        } else {
            assert_eq!(asked.route, "/api/agent/resolve-session");
            engine_polls.fetch_add(1, Ordering::Relaxed);
            json!({ "sendName": "test-name" })
        };
        value.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        (200, value)
    });
    let run = |value: Value, code: i32, args: &[&str]| {
        *lock(&reply) = value;
        let output = home.run(&[&["open-session", "codex/example"], args].concat());
        assert_eq!(output.code, code, "{output:?}");
        output.stdout.lines().last().unwrap_or_default().to_owned()
    };
    assert_eq!(run(json!({ "result": "live" }), 0, &[]), "live: no Send name (its name is not unique)");
    assert_eq!(run(json!({ "result": "live", "sendName": "sample" }), 0, &[]), "live: sample");
    assert_eq!(run(json!({ "result": "opened" }), 3, &[]), "opened, not live: it is not live yet");
    let noted = json!({ "result": "opened", "notes": ["Select it."] });
    assert_eq!(run(noted, 3, &["--wait", "0"]), "opened, not live: Select it.");
    assert_eq!(run(json!({ "result": "refused", "message": "busy" }), 4, &[]), "refused: busy");
    for seconds in ["-1", "1.5", "61"] {
        run(json!({}), 2, &["--wait", seconds]);
    }
    assert_eq!(polls.load(Ordering::Relaxed), 0);
    let start = Instant::now();
    let last: Value =
        serde_json::from_str(&run(json!({ "result": "opened" }), 0, &["--wait", "60", "--json"])).unwrap();
    assert_eq!((&last["result"], &last["sendName"]), (&json!("live"), &json!("test-name")));
    assert_eq!(polls.load(Ordering::Relaxed), 1);
    assert!((1_000..3_000).contains(&start.elapsed().as_millis()), "{:?}", start.elapsed());
    let sent = json!({ "reference": "codex/example", "configDir": home.path(".claude") });
    assert!(bodies(&home).iter().all(|body| *body == sent));
}

/// `test/desktop-wake.test.mjs` 869: the printed lines of the command
#[test]
fn open_session_of_another_machine_prints_its_send_name_and_then_the_note_on_its_own_line() {
    let note =
        "If the session is closed on test, ASB there starts it with no window for one turn when it gets a message.";
    let home = session_home(move |asked| {
        let fields = if asked.route == "/api/agent/open-session" {
            json!({ "apiVersion": 1, "ok": true, "command": "open-session", "result": "opened", "location": "member", "notes": [note] })
        } else {
            json!({ "apiVersion": 1, "ok": true, "sendName": "test-made-up-wake-task" })
        };
        (200, fields)
    });
    let output = home.run(&["open-session", "codex/example", "--wait", "10"]);
    assert_eq!(output, Output::new(0, &format!("live: test-made-up-wake-task\n{note}\n"), ""));
}

/// 1.26.0 asks for the home folder when it loads, before it looks at the words.
#[test]
fn a_home_that_node_cannot_give_ends_each_command() {
    let home = Home::new("desktop");
    let long = "x".repeat(5000);
    let commands: [&[&str]; 7] = [
        &["status"],
        &["bogus"],
        &["claude-hook", "status"],
        &["agy-hook", "status"],
        &["agy-hook", "Stop"],
        &["agy-title"],
        &["claude-wait"],
    ];
    for args in commands {
        let output = home.run_with(args, &[("HOME", &long)], b"{}");
        let error = "SystemError [ERR_SYSTEM_ERROR]: A system error occurred: uv_os_homedir returned ENOBUFS (no buffer space available)\n";
        assert_eq!(output, Output::new(1, "", error), "{args:?}");
    }
}

#[test]
fn a_slow_or_too_large_status_reply_is_a_failed_connection() {
    let failed = |message: &str| json!({ "ok": false, "command": "status", "error": { "code": "connection_failed", "message": message } });
    let with_root = |length: usize| {
        Home::with(
            "desktop",
            Box::new(move |engine, asked| {
                let (status, reply) = engine.reply(asked);
                let missing = length - reply.to_string().len();
                (status, with(&reply, "rootDir", format!("/opt/asb{}", "x".repeat(missing))))
            }),
        )
    };
    with_root(16 * 1024).json(0, &["status"]);
    let too_large = with_root(16 * 1024 + 1).json(1, &["status"]);
    assert_eq!(too_large, failed("The running ASB instance sent too much data."));
    let slow = Home::with(
        "desktop",
        Box::new(|engine, asked| {
            std::thread::sleep(Duration::from_secs(3));
            engine.reply(asked)
        }),
    );
    let start = Instant::now();
    assert_eq!(slow.json(1, &["status"]), failed("The running ASB instance did not reply in time."));
    assert!((2_000..2_900).contains(&start.elapsed().as_millis()), "{:?}", start.elapsed());
}

/// Only an open board that is behind makes the command wait.
#[test]
fn a_pending_backend_with_no_open_board_gets_one_status_request_after_the_write() {
    let asked_status = Arc::new(AtomicU32::new(0));
    let count = asked_status.clone();
    let home = Home::with(
        "desktop",
        Box::new(move |engine, asked| {
            let (status, reply) = engine.reply(asked);
            if asked.route != "/api/agent/status" {
                return (status, reply);
            }
            count.fetch_add(1, Ordering::Relaxed);
            (status, with(&reply, "backendRevision", Value::Null))
        }),
    );
    let input = home.input(&json!({ "label": "New" }));
    let reply = home.json(1, &["sources", "update", "codex", "--file", &input]);
    assert_eq!(reply["verification"]["backend"], json!({ "status": "pending", "sourcesRevision": null }));
    assert_eq!((&reply["changed"], &reply["verification"]["saved"]["status"]), (&json!(true), &json!("verified")));
    // One before the write and one after it.
    assert_eq!(asked_status.load(Ordering::Relaxed), 2);
}
