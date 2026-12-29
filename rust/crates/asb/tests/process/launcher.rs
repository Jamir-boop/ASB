//! `asb` with no command and `asb --follow` as real programs (`asb-desktop.test.mjs`).

use std::fs;
use std::os::unix::fs::OpenOptionsExt as _;
use std::process::Command;

use asb_core::platform::Env;
use rustix::fs::{CWD, FileType, Mode, OFlags, mknodat};
use rustix::process::Signal;
use serde_json::{Value, json};

use crate::engine::{Engine, token};
use crate::support::{End, World, signal, wait_for};

/// `asb-desktop.test.mjs` 86
#[test]
fn the_launcher_asks_a_running_engine_for_the_window_and_only_a_window_that_shows_ends_it() {
    for (kind, shown) in [("messages", true), ("messages", false), ("search", true)] {
        let service = json!({ "service": true, "pid": std::process::id() });
        let replies = [("GET /api/service", service), ("POST /api/engine/show-window", json!({ "shown": shown }))];
        let engine = Engine::new(replies.map(|(route, body)| (route.to_owned(), (200, body))).into());
        let mut world = World::new();
        let runtime = engine.home.path().join("runtime");
        world.set(&[("XDG_RUNTIME_DIR", runtime.to_str().unwrap()), ("ASB_OPEN_WINDOW", kind)]);
        world.set(&[("ASB_SYSTEM_INSTALL", "1"), ("FAKE_BOARD", "exit0")]);
        let stdout = format!("ASB: http://127.0.0.1:{}\n", world.record().unwrap().port);
        let end = world.launch(&[]).end();
        let stdout = if shown { String::new() } else { stdout };
        assert_eq!(end, End { code: Some(0), signal: None, stdout, stderr: String::new() });
        let requests = engine.take_records();
        let shows: Vec<_> = requests.iter().filter(|[route, ..]| *route != "GET /api/service").collect();
        assert_eq!(shows, [&[json!("POST /api/engine/show-window"), json!(token()), json!({ "window": kind })]]);
        // A click that only shows the open board starts no program.
        assert!(if shown { world.log().is_empty() } else { world.log().contains("board: line ") }, "{}", world.log());
    }
}

/// `scripts/asb-desktop.mjs:71`. The icon of the package is a pipe, so its read waits, as on a slow disk.
#[test]
fn a_signal_during_the_icon_step_opens_no_window() {
    for (kind, bit) in [(Signal::TERM, 14), (Signal::INT, 1)] {
        let world = World::new();
        let icons = world.path("pkg/assets/icons");
        fs::remove_file(world.path("pkg/assets")).unwrap();
        fs::create_dir_all(&icons).unwrap();
        let icon = icons.join("local.asb.AgentSwitchBoard.svg");
        mknodat(CWD, &icon, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
        let _engine = world.engine();
        let launcher = world.launch(&[]);
        // It opens only while the launcher reads.
        let mut options = fs::OpenOptions::new();
        options.write(true).custom_flags(OFlags::NONBLOCK.bits() as i32);
        let icon = wait_for("the icon step", || options.open(&icon).ok());
        signal(launcher.pid, kind);
        wait_for("the signal in the launcher", || {
            let status = fs::read_to_string(format!("/proc/{}/status", launcher.pid)).unwrap();
            let caught = status.lines().find_map(|line| line.strip_prefix("SigCgt:")).unwrap();
            (u64::from_str_radix(caught.trim(), 16).unwrap() >> bit & 1 == 0).then_some(())
        });
        drop(icon);
        assert_eq!(launcher.end(), End { code: Some(0), signal: None, stdout: String::new(), stderr: String::new() });
        assert!(!world.log().contains("board: "), "{}", world.log());
        assert!(world.path("h/data/applications/local.asb.AgentSwitchBoard.desktop").exists(), "the step ends");
    }
}

/// `asb-desktop.test.mjs` 740
#[test]
fn the_follow_command_ends_with_one_message_and_code_2_for_each_bad_line() {
    let world = World::new();
    let long = format!("{{\"pid\":10,\"token\":\"{}\"}}\n", "t".repeat(5000));
    for input in [
        "",
        "\n",
        "not json\n",
        "[]\n",
        "{\"pid\":10}\n",
        "{\"token\":\"t\"}\n",
        "{\"pid\":0,\"token\":\"t\"}\n",
        "{\"pid\":1.5,\"token\":\"t\"}\n",
        "{\"pid\":\"10\",\"token\":\"t\"}\n",
        "{\"pid\":2147483648,\"token\":\"t\"}\n",
        "{\"pid\":10,\"token\":\"\"}\n",
        "{\"pid\":10,\"token\":5}\n",
        &long,
    ] {
        let end = world.start(Command::new(world.path("pkg/scripts/asb")).arg("--follow"), &Env::new(), input).end();
        let stderr = "ASB follow mode needs one JSON line with the engine pid and token on stdin.\n".to_owned();
        assert_eq!(end, End { code: Some(2), signal: None, stdout: String::new(), stderr }, "{input:.30}");
    }
}

/// `asb-group.test.mjs` 219: the launcher gives each word to the program, and the program asks the running engine.
#[test]
fn the_launcher_runs_the_group_and_network_commands() {
    let group = json!({ "inGroup": false, "members": [] });
    let phone = json!({ "enabled": false, "bindAddresses": [], "addresses": [], "port": 4630 });
    let replies = [("GET /api/group", group.clone()), ("GET /api/phone", phone.clone())];
    let engine = Engine::new(replies.map(|(route, body)| (route.to_owned(), (200, body))).into());
    let mut world = World::new();
    world.set(&[("XDG_RUNTIME_DIR", engine.home.path().join("runtime").to_str().unwrap())]);
    for (area, reply) in [("group", group), ("network", phone)] {
        let end = world.launch(&[area, "status", "--json"]).end();
        assert_eq!((end.code, &*end.stderr), (Some(0), ""), "{area}");
        assert_eq!(serde_json::from_str::<Value>(&end.stdout).unwrap(), reply, "{area}");
    }
}
