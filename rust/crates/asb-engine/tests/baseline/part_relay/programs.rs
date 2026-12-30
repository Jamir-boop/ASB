//! What the update of 2.x has more than 1.26.0 (C-11 of the allowed differences): the packed programs of each system, the refusals of a sender, the task that
//! gets the programs of the other systems, and the start of the program of the new package.

use asb_engine::group::version::MAX_PACKAGE_BYTES;
use std::io::Write as _;

use asb_core::machine_update::{archive_hash, program_system, sha256_hex, systems_dir, unpack_program};
use asb_engine::group::GroupUpdater as _;
use asb_engine::update::{MachineUpdate, UpdateOptions, UpdaterCommand, start_updater};

use super::update::{Updater, asb, build, install, package_reply, packed, programs};
use super::*;

const FILES: [&str; 3] = ["package.json", "src/build.txt", "scripts/asb-package.mjs"];

/// A sender whose package has the programs for `system`.
fn sender(updater: &Updater, system: &str) -> UpdateOptions {
    let root = install(updater.folder.path(), &updater.asb, &FILES, &programs(system, b"program"));
    UpdateOptions { root, files: &FILES, ..updater.options(updater.asb.clone()) }
}

#[test]
fn a_sender_says_why_it_has_no_package_for_the_machine_that_asks() {
    run(async {
        let updater = Updater::user(asb("a", 1000));
        let update = MachineUpdate::new(sender(&updater, "win32-x64"));
        let refusal = async |query: &[(&str, &str)]| {
            let reply = package_reply(&update, query).await;
            let error = js::parse(&reply.body).unwrap()["error"].as_str().unwrap_or_default().to_owned();
            // The group of the other machine cuts the text at 200 units.
            assert!(js::utf16_len(&error) <= 200, "{error}");
            (reply.status, error)
        };
        let by_hand = "The machine that gets this update has an ASB that cannot change to ASB 2 by itself. Install ASB 2.0.0 there by hand.";
        assert_eq!(refusal(&[]).await, (409, by_hand.into()));
        assert_eq!(refusal(&[("other", "linux-x64")]).await, (409, by_hand.into()));
        for system in [
            "",
            "linux",
            "linux-",
            "-x64",
            "Linux-x64",
            "linux-x64-gnu",
            "linux-x64-musl-musl",
            "../x-y",
            "linux-x64\n",
        ] {
            assert_eq!(refusal(&[("system", system)]).await, (400, "Invalid system.".into()), "{system}");
        }
        let unknown = "ASB has no programs for the system of the machine that gets this update.";
        for system in ["darwin-arm64", "linux-riscv64", "freebsd-x64", "linux-ia32-musl"] {
            assert_eq!(refusal(&[("system", system)]).await, (409, unknown.into()));
        }
        let not_yet = "The machine that sends this update does not have the programs for the system of the machine that gets it. Try again in some minutes.";
        assert_eq!(refusal(&[("system", "linux-arm64")]).await, (409, not_yet.into()));
        // Windows on ARM runs the x64 programs.
        for system in ["win32-x64", "win32-arm64"] {
            assert_eq!(refusal(&[("system", system)]).await, (200, String::new()));
        }
        // The first system of the query counts.
        assert_eq!(refusal(&[("system", "win32-x64"), ("system", "x")]).await.0, 200);
    });
}

#[test]
fn the_program_of_a_system_comes_out_of_its_archive() {
    let long = vec![7; 1300];
    let archive = packed(&[("asb-board", &long), ("dir/asb", b"no"), ("asb", &long), ("asb-tray", b"")]);
    assert_eq!(unpack_program(&archive, "asb").unwrap(), long);
    for (name, bytes) in
        [("asb.exe", &archive[..]), ("asb", &archive[..archive.len() / 2]), ("asb", b"no archive"), ("asb", b"")]
    {
        assert!(unpack_program(bytes, name).is_err(), "{name}");
    }
    // A size that is larger than the archive.
    let mut raw = vec![0; 512];
    raw[..3].copy_from_slice(b"asb");
    raw[124..135].copy_from_slice(b"77777777777");
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&raw).unwrap();
    assert!(unpack_program(&gzip.finish().unwrap(), "asb").is_err());
    assert_eq!(program_system("win32-arm64"), Some("win32-x64"));
    assert_eq!((program_system("linux-x64-musl"), program_system("linux-x86")), (Some("linux-x64-musl"), None));
    assert_eq!(archive_hash(br#"{"linux-x64":"ab"}"#, "linux-x64").as_deref(), Some("ab"));
    assert_eq!((archive_hash(b"[]", "linux-x64"), archive_hash(br#"{"linux-x64":1}"#, "linux-x64")), (None, None));
    let folder = |variables: &[(&str, &str)], platform| systems_dir(&env(variables), platform, "/home/a");
    assert_eq!(folder(&[], Platform::Linux), "/home/a/.local/share/asb/systems");
    assert_eq!(folder(&[("XDG_DATA_HOME", "/data")], Platform::Linux), "/data/asb/systems");
    let local = [("LOCALAPPDATA", r"C:\Users\a\AppData\Local")];
    assert_eq!(folder(&local, Platform::Windows), r"C:\Users\a\AppData\Local\asb\systems");
}

/// A member with this version.
fn peer(machine_id: &str, letter: &str) -> PollerState {
    let mut state = member(machine_id, if machine_id == B { "beta" } else { "gamma" });
    state.member.version = Some(asb(letter, 1000));
    state
}

#[test]
fn an_engine_gets_the_programs_of_the_other_systems_from_the_members_with_the_same_build() {
    run(async {
        let updater = Updater::user(asb("a", 1000));
        // The hash list has two systems, and only one archive is here.
        let root = install(updater.folder.path(), &updater.asb, &FILES, &programs("linux-x64", b"program"));
        let [(name, archive), _] = programs("win32-x64", b"windows");
        let own = fs::read(format!("{root}/programs/linux-x64.tar.gz")).unwrap();
        let hashes = json!({ "linux-x64": sha256_hex(&own), "win32-x64": sha256_hex(&archive) });
        fs::write(format!("{root}/programs/sha256.json"), hashes.to_string()).unwrap();
        // The archives of an older build.
        fs::create_dir_all(at(&updater.folder, &format!("systems/{}", build("f")))).unwrap();

        let group = Rc::new(TestGroup::default());
        let offline = PollerState { is_online: false, ..peer(C, "a") };
        group.members.replace(vec![offline, peer(ABSENT, "b"), peer(B, "a"), peer(C, "a")]);
        let client = Rc::new(TestClient::default());
        let data = |bytes: &[u8]| base64::Engine::encode(&base64::prelude::BASE64_STANDARD, bytes);
        let package = |bytes: &[u8]| json!({ "build": build("a"), "files": [{ "path": name, "data": data(bytes) }] });
        let answers = Rc::new(RefCell::new(vec![
            // One round has one request for each member.
            Err(lost(false)),
            reply(409, json!({ "error": "x" })),
            Err(lost(false)),
            reply(500, json!({})),
            reply(200, with(&package(&archive), "build", build("b"))),
            reply(200, package(b"other bytes")),
            reply(200, package(&archive)),
        ]));
        answers.borrow_mut().reverse();
        let next = answers.clone();
        client.answers(move |_| next.borrow_mut().pop().expect("no more requests"));
        let options = UpdateOptions {
            root: root.clone(),
            files: &FILES,
            systems_wait_ms: [1, 1],
            ..updater.options(updater.asb.clone())
        };
        let update = MachineUpdate::new(options);
        let file = at(&updater.folder, &format!("systems/{}/win32-x64.tar.gz", build("a")));
        assert_eq!(package_reply(&update, &[("system", "win32-x64")]).await.status, 409);
        update.keep_systems(group.clone(), client.clone());
        until("the archive", || fs::exists(&file).unwrap()).await;
        until("the end of the older archives", || crate::support::names(at(&updater.folder, "systems")).len() == 1)
            .await;
        assert_eq!((fs::read(&file).unwrap(), answers.borrow().len()), (archive, 0));
        let calls = client.calls.take();
        let machines: Vec<&str> = calls.iter().map(machine_of).collect();
        assert_eq!(machines, [B, C, B, C, B, C, B]);
        for call in &calls {
            assert_eq!((&*call.path, call.method), ("/peer/v1/package?system=win32-x64", "GET"));
            assert_eq!((call.timeout, call.max_bytes), (Duration::from_secs(60), MAX_PACKAGE_BYTES));
        }
        // One line for each text. No update state changes.
        let from = |name: &str, error: &str| format!("ASB cannot get the programs for win32-x64 from {name}: {error}");
        let wanted = [
            from("beta", "timeout"),
            from("gamma", "HTTP 500"),
            from("beta", "it has another build"),
            from("gamma", "the files are not the ones of this build"),
        ];
        assert_eq!(*updater.logs.borrow(), wanted);
        assert!(!fs::exists(&updater.directory).unwrap());
        // This machine can update a Windows member now. An engine with all archives asks nobody.
        let reply = package_reply(&update, &[("system", "win32-x64")]).await;
        let files = js::parse(&reply.body).unwrap()["files"].clone();
        assert_eq!((reply.status, &files.as_array().unwrap().last().unwrap()["path"]), (200, &json!(name)));
        update.keep_systems(group, client.clone());
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(client.calls.borrow().len(), 0);
    });
}

const ABSENT: &str = "dddddddddddddddd";

#[test]
fn the_updater_is_a_detached_program_with_the_whole_environment_and_its_output_in_the_log() {
    run(async {
        let folder = short_folder();
        let program = at(&folder, "asb");
        let script = "#!/bin/sh\nprintf '%s|' \"$@\" \"$PWD\" \"$MADE_UP\"\necho error >&2\nread -r line || echo \"no input\"\ncut -d ' ' -f 5,6 /proc/self/stat\nexit 3\n";
        fs::write(&program, script).unwrap();
        set_mode(&program, 0o755).unwrap();
        let output = at(&folder, "update.log");
        fs::write(&output, "a longer text of the last update, which goes away".repeat(9)).unwrap();
        let command = UpdaterCommand {
            program: program.clone(),
            args: vec!["asb-update".into(), "{\"a\":\"ü b\"}".into()],
            env: env(&[("MADE_UP", "ü"), ("PATH", "/usr/bin:/bin")]),
            folder: at(&folder, ""),
            output: output.clone(),
        };
        assert_eq!(start_updater(&command).unwrap().await, Some(3));
        let text = fs::read_to_string(&output).unwrap();
        let home = folder.path().to_str().unwrap();
        let (start, ids) = text.split_once("no input\n").unwrap();
        assert_eq!(start, format!("asb-update|{{\"a\":\"ü b\"}}|{home}|ü|error\n"));
        // The leader of an own session: the end of the engine does not end it.
        let (group, session) = ids.trim().split_once(' ').unwrap();
        assert_eq!(group, session);
        assert_ne!(session, rustix::process::getsid(None).unwrap().as_raw_nonzero().to_string());
        // An empty `HOME` gives an empty home folder: the updater starts in the folder of the engine.
        let no_home = UpdaterCommand { folder: String::new(), ..command.clone() };
        assert_eq!(start_updater(&no_home).unwrap().await, Some(3));
        let text = fs::read_to_string(&output).unwrap();
        let engine = std::env::current_dir().unwrap();
        assert!(text.starts_with(&format!("asb-update|{{\"a\":\"ü b\"}}|{}|ü|error\n", engine.display())), "{text}");
        let missing = UpdaterCommand { program: at(&folder, "none"), ..command };
        let error = start_updater(&missing).err().unwrap();
        assert_eq!(error.to_string(), format!("spawn {} ENOENT", missing.program));
    });
}

#[test]
fn an_updater_that_cannot_start_is_a_failure_with_a_plain_text() {
    run(async {
        let updater = Updater::user(asb("a", 1000));
        let other = Updater::user(asb("b", 2000));
        let package = sender(&other, "linux-x64");
        let body = package_reply(&MachineUpdate::new(package), &[("system", "linux-x64")]).await.body;
        // The usual start, with a home folder that is not there.
        let options = UpdateOptions { start: Box::new(start_updater), ..updater.options(updater.asb.clone()) };
        let update = MachineUpdate::new(options);
        let error = update.start(ready(Ok(read_json(&body)))).await.unwrap_err();
        assert_eq!(error.message, units("ASB cannot save or start the new version."));
        let [line] = &updater.logs.take()[..] else { panic!("one line") };
        assert!(line.starts_with("ASB cannot start its update: spawn "), "{line}");
        assert_eq!(crate::support::names(&updater.directory), ["state.json", "update.log"]);
    });
}
