//! The relay process and the updater on Windows, with real programs of Windows in their places. `part_relay` has the ported tests.

use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use asb_core::js::Lossless;
use asb_core::machine_group::AsbVersion;
use asb_core::machine_update::{program_archive, sha256_hex, write_update_state};
use asb_core::platform::{Env, Platform, current_env};
use asb_core::safe_file::remove_all;
use asb_engine::group::version::{UpdateState, UpdateStatus};
use asb_engine::group::{GroupError, GroupUpdater as _};
use asb_engine::relay::{EndSignal, RelayCommand, start_relay};
use asb_engine::update::{MachineUpdate, UpdateOptions};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;

use crate::http::local;

const SYSTEM: &str = "win32-x64";

fn system_program(name: &str) -> String {
    format!(r"{}\System32\{name}", std::env::var("SystemRoot").unwrap())
}

fn relay(program: &str, args: &[&str], env: Env) -> RelayCommand {
    RelayCommand { program: program.into(), args: args.iter().map(|arg| (*arg).to_owned()).collect(), env }
}

#[test]
fn a_real_relay_process_ends_with_its_input_or_with_a_kill() {
    local(async {
        // `findstr` reads its input to the end and gives 1 with no match.
        let search = relay(&system_program("findstr.exe"), &["made-up"], current_env());
        let process = start_relay(&search).unwrap();
        drop(process.input);
        assert_eq!(process.exit.await, Some(1));

        let command = system_program("cmd.exe");
        let env = current_env().into_iter().chain([("ASB_X".to_owned(), "made-up".to_owned())]).collect();
        let mut process = start_relay(&relay(&command, &["/d", "/c", "echo %ASB_X%& pause"], env)).unwrap();
        let mut line = [0; 9];
        process.output.read_exact(&mut line).await.unwrap();
        assert_eq!(&line, b"made-up\r\n");
        (process.signal)(EndSignal::Kill);
        assert!(process.exit.await.is_some_and(|code| code != 0));

        let missing = start_relay(&relay(r"C:\nonexistent\bun.exe", &[], current_env()));
        assert_eq!(missing.err().unwrap().kind(), io::ErrorKind::NotFound);
    });
}

fn build(letter: &str) -> String {
    letter.repeat(40)
}

/// A gzip file of a `ustar` archive with this file.
fn packed(name: &str, bytes: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut archive = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut header = [0; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[124..135].copy_from_slice(format!("{:011o}", bytes.len()).as_bytes());
    header[156] = b'0';
    archive.write_all(&header).unwrap();
    archive.write_all(bytes).unwrap();
    archive.write_all(&vec![0; bytes.len().next_multiple_of(512) - bytes.len() + 1024]).unwrap();
    archive.finish().unwrap()
}

/// A package of the build `b` whose updater is this program.
fn package(program: &[u8]) -> Value {
    let archive = packed("asb.exe", program);
    let hashes = json!({ SYSTEM: sha256_hex(&archive) }).to_string();
    let files = [
        ("package.json", b"{}".to_vec()),
        ("src/build.txt", format!("{} 2\n", build("b")).into_bytes()),
        ("scripts/asb-package.mjs", b"//".to_vec()),
        ("programs/sha256.json", hashes.into_bytes()),
        (&program_archive(SYSTEM), archive),
    ];
    let files: Vec<_> =
        files.iter().map(|(path, bytes)| json!({ "path": path, "data": BASE64_STANDARD.encode(bytes) })).collect();
    json!({ "api": 1, "version": "1.26.0", "build": build("b"), "builtAtMs": 2000, "files": files })
}

fn updater(folder: &Path) -> (MachineUpdate, String) {
    let asb = AsbVersion { version: "1.26.0".into(), build: build("a"), build_at_ms: 1000 };
    let mut env = current_env();
    env.insert("ASB_INSTALLED_LAUNCHER".into(), r"C:\made-up\asb.cmd".into());
    let home = folder.to_str().unwrap();
    let options = UpdateOptions::new(asb, r"C:\made-up\asb\releases\1.26.0", &env, Platform::Windows, home);
    let directory = format!(r"{home}\update");
    let options = UpdateOptions {
        directory: directory.clone(),
        system: SYSTEM.into(),
        now: Arc::new(|| 1_000_000),
        log: Box::new(|line| println!("{line}")),
        ..options
    };
    (MachineUpdate::new(options), directory)
}

async fn start(update: &MachineUpdate, package: Value) -> Result<(), GroupError> {
    update.start(Box::pin(async { Ok(Lossless::from(package)) })).await
}

#[test]
fn an_update_starts_while_the_program_of_an_earlier_updater_still_runs() {
    local(async {
        let folder = tempfile::tempdir().unwrap();
        let (update, directory) = updater(folder.path());
        // The updater of an earlier start hangs.
        let build_folder = format!(r"{directory}\{}", build("b"));
        let program = format!(r"{build_folder}\program\1\asb.exe");
        fs::create_dir_all(Path::new(&program).parent().unwrap()).unwrap();
        fs::copy(system_program("ping.exe"), &program).unwrap();
        let mut first = Command::new(&program).args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap();

        // `tar asb-update <json>` writes to stderr that it does not know these options, and does not give 0. Other programs of Windows have their texts in
        // a file of their own, which a copy does not find.
        start(&update, package(&fs::read(system_program("tar.exe")).unwrap())).await.unwrap();
        assert!(Path::new(&format!(r"{build_folder}\program\1000000\asb.exe")).is_file());
        let mut state = update.state().await;
        for _ in 0..400 {
            if state.state != UpdateState::Running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            state = update.state().await;
        }
        assert_eq!(state, UpdateStatus::not_finished());
        let log = fs::read_to_string(format!(r"{directory}\update.log")).unwrap();
        assert!(!log.trim().is_empty(), "{log:?}");

        // A start that fails gives its text, and only the program that runs stays.
        let error = start(&update, package(b"no program")).await.unwrap_err();
        assert_eq!((error.status_code, error.message), (409, "ASB cannot save or start the new version.".into()));
        assert!(first.try_wait().unwrap().is_none());
        assert!(!Path::new(&format!(r"{build_folder}\package")).exists());
        assert!(Path::new(&program).is_file());

        first.kill().unwrap();
        first.wait().unwrap();
        start(&update, package(b"no program")).await.unwrap_err();
        assert!(!Path::new(&build_folder).exists());
    });
}

/// Node.js deletes a read-only file on Windows too.
#[test]
fn the_state_is_written_again_and_a_delete_takes_read_only_files() {
    let folder = tempfile::tempdir().unwrap();
    let directory = folder.path().join("update");
    let directory = directory.to_str().unwrap();
    for state in ["running", "failed"] {
        write_update_state(directory, &json!({ "state": state }).into()).unwrap();
        let text = fs::read_to_string(format!(r"{directory}\state.json")).unwrap();
        assert_eq!(text, format!("{{\"schema\":1,\"state\":\"{state}\"}}\n"));
    }
    fs::create_dir_all(format!(r"{directory}\a\b")).unwrap();
    let file = format!(r"{directory}\a\b\c");
    fs::write(&file, "x").unwrap();
    let mut rights = fs::metadata(&file).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&file, rights).unwrap();
    remove_all(directory).unwrap();
    assert!(!Path::new(directory).exists());
    remove_all(directory).unwrap();
}
