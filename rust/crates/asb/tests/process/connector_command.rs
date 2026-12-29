//! `asb connector` with a stdout that takes no text, and `asb connector send -` with each kind of stdin (`scripts/asb-connector.mjs:1261` and `:1302`).

use std::fs;
use std::io::{self, Write as _};
use std::process::{Child, Command, Stdio};

use asb_core::process::start;
use rustix::fs::{OFlags, fcntl_setfl};
use serde_json::{Value, json};

use crate::support::{World, wait_for};

const CONFIG: &str = "h/config/asb/connector.json";

/// One paired account with a made-up secret. The saved public address keeps the command from a search for Tailscale.
fn paired() -> World {
    let mut world = World::new();
    let programs = world.path("bin").to_str().unwrap().to_owned();
    world.set(&[("PATH", &programs)]);
    let account = json!({ "deviceId": "c".repeat(12), "token": "c".repeat(43), "secret": "c".repeat(43), "message": true,
        "addresses": ["127.0.0.1"], "gatewayPort": 1048, "fingerprint": "c".repeat(64), "app": "chatgpt", "title": "GPT work" });
    let config =
        json!({ "schema": 2, "port": 1048, "publicUrl": "https://pc.example.net", "connectors": { "work": account } });
    fs::create_dir_all(world.path("h/config/asb")).unwrap();
    fs::write(world.path(CONFIG), config.to_string()).unwrap();
    world
}

fn connector(world: &World, args: &[&str], [stdin, stdout, stderr]: [Stdio; 3]) -> Child {
    let mut command = Command::new(world.path("pkg/bin/asb"));
    command.arg("connector").args(args).env_clear().envs(&world.env).current_dir(world.home());
    start(command.stdin(stdin).stdout(stdout).stderr(stderr)).unwrap()
}

/// The exit code, stdout, and stderr.
fn end_of(child: Child) -> (Option<i32>, String, String) {
    let output = child.wait_with_output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (output.status.code(), text(output.stdout), text(output.stderr))
}

fn full_disk() -> Stdio {
    fs::OpenOptions::new().write(true).open("/dev/full").unwrap().into()
}

fn closed_pipe() -> Stdio {
    io::pipe().unwrap().1.into()
}

/// The new secret counts already, so a person must see that its URL is lost. The error has no part of the URL.
#[test]
fn a_stdout_that_takes_no_text_ends_the_command_with_code_1_and_no_secret_in_the_error() {
    for (stdout, error) in
        [(full_disk(), "Error: ENOSPC: no space left on device, write\n"), (closed_pipe(), "Error: write EPIPE\n")]
    {
        let world = paired();
        let secret = || {
            let config: Value = serde_json::from_str(&fs::read_to_string(world.path(CONFIG)).unwrap()).unwrap();
            config["connectors"]["work"]["secret"].as_str().unwrap().to_owned()
        };
        let old = secret();
        let end = end_of(connector(&world, &["rotate", "--name", "work"], [Stdio::null(), stdout, Stdio::piped()]));
        assert_eq!(end, (Some(1), String::new(), error.to_owned()));
        let new = secret();
        assert_ne!(new, old);
        // With a stdout that works, the same secret is in the URL.
        let (code, url, error) =
            end_of(connector(&world, &["url", "--name", "work"], [Stdio::null(), Stdio::piped(), Stdio::piped()]));
        assert_eq!((code, &*error), (Some(0), ""));
        assert!(url.starts_with("https://pc.example.net/") && url.contains(&new) && url.ends_with('\n'));
    }
    // A usage error has code 2 only when its text goes out.
    for (stderr, code) in [(Stdio::null(), 2), (full_disk(), 1), (closed_pipe(), 1)] {
        let end = end_of(connector(&paired(), &["made-up"], [Stdio::null(), Stdio::null(), stderr]));
        assert_eq!(end.0, Some(code));
    }
}

const SEND: [&str; 4] = ["send", "--name", "work", "-"];

#[test]
fn a_message_from_a_folder_a_write_only_file_or_an_input_with_no_end_gives_the_error_of_the_baseline() {
    let world = paired();
    let write_only = fs::File::create(world.path("write-only")).unwrap();
    for (stdin, error) in [
        (fs::File::open(world.home()).unwrap(), "Message text needs 1 to 8000 characters."),
        (write_only, "EBADF: bad file descriptor, read\n"),
        (fs::File::open("/dev/zero").unwrap(), "Invalid string length\n"),
    ] {
        let end = end_of(connector(&world, &SEND, [stdin.into(), Stdio::piped(), Stdio::piped()]));
        assert_eq!((end.0, &*end.1), (Some(1), ""));
        assert!(end.2.starts_with(&format!("asb connector: {error}")), "{}", end.2);
    }
}

#[test]
fn a_message_from_a_pipe_that_another_program_made_nonblocking_goes_out_whole() {
    let world = paired();
    let (reader, mut writer) = io::pipe().unwrap();
    fcntl_setfl(&reader, OFlags::NONBLOCK).unwrap();
    writer.write_all(b"Made-up ").unwrap();
    let kept = reader.try_clone().unwrap();
    let child = connector(&world, &SEND, [reader.into(), Stdio::piped(), Stdio::piped()]);
    // It took the first part, and now it waits (or it ended, which the exit code shows).
    wait_for("the wait for more text", || {
        let state = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
        let state = state.rsplit_once(") ").unwrap().1.as_bytes()[0];
        (rustix::io::ioctl_fionread(&kept).unwrap() == 0 && matches!(state, b'S' | b'Z')).then_some(())
    });
    drop(kept);
    let _ = writer.write_all("t\u{e9}xt".as_bytes());
    drop(writer);
    let (code, line, error) = end_of(child);
    assert_eq!((code, &*error), (Some(0), ""));
    assert!(line.starts_with("Queued message ") && line.contains(" for \"work\". "), "{line}");
    let files = world.files().into_keys().filter(|file| file.starts_with("h/state") || file.starts_with("state"));
    let texts: Vec<_> = files.filter_map(|file| fs::read_to_string(world.home().join(file)).ok()).collect();
    assert!(texts.iter().any(|text| text.contains("Made-up t\u{e9}xt")), "{texts:?}");
}
