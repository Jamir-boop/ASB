//! `test/machine-update.test.mjs`: the package, the saved state, and the start of the updater. `part_group/updates.rs` has the compare rule and the
//! automatic update; the steps of the updater program are in the part of that program.

use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::Stdio;

use asb_core::machine_group::AsbVersion;
use asb_core::machine_update::{program_archive, program_system, sha256_hex, write_update_state};
use asb_core::package_files::{RUNTIME_FILES, executable};
use asb_engine::gateway::TextReply;
use asb_engine::group::version::{UpdateStatus, is_musl_program, system_name};
use asb_engine::group::{GroupError, GroupUpdater as _};
use asb_engine::update::{InstallKind, MachineUpdate, UpdateOptions, UpdaterCommand, install_kind};
use base64::prelude::{BASE64_STANDARD, Engine as _};

use super::*;

pub const USER_ROOT: &str = "/home/a/.local/share/asb/releases/1.26.0/";
const LAUNCHER: &str = "/home/a/.local/bin/asb";
const BAD_PACKAGE: &str = "The other machine sent a package that ASB cannot use.";
const NOT_STARTED: &str = "ASB cannot save or start the new version.";
const SOURCE_FOLDER: &str = "This ASB runs from a source folder.";

pub fn build(letter: &str) -> String {
    letter.repeat(40)
}

pub fn asb(letter: &str, build_at_ms: i64) -> AsbVersion {
    AsbVersion { version: "1.26.0".into(), build: build(letter), build_at_ms }
}

fn own() -> AsbVersion {
    asb("a", 1000)
}

fn newer() -> AsbVersion {
    asb("b", 2000)
}

/// A gzip file of a `ustar` archive with these files.
pub fn packed(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    for (name, bytes) in files {
        let mut header = [0; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[124..135].copy_from_slice(format!("{:011o}", bytes.len()).as_bytes());
        header[156] = b'0';
        header[257..262].copy_from_slice(b"ustar");
        archive.write_all(&header).unwrap();
        archive.write_all(bytes).unwrap();
        archive.write_all(&vec![0; bytes.len().next_multiple_of(512) - bytes.len()]).unwrap();
    }
    archive.write_all(&[0; 1024]).unwrap();
    archive.finish().unwrap()
}

/// The two files of the packed programs of a system, with this `asb` program.
pub fn programs(system: &str, program: &[u8]) -> [(String, Vec<u8>); 2] {
    let name = if system.starts_with("win32") { "asb.exe" } else { "asb" };
    let archive = packed(&[("asb-board", b"board"), (name, program), ("asb-tray", b"")]);
    let hashes = json!({ system: sha256_hex(&archive) }).to_string();
    [(program_archive(system), archive), ("programs/sha256.json".into(), hashes.into())]
}

fn file(path: &str, bytes: impl AsRef<[u8]>) -> Value {
    json!({ "path": path, "data": BASE64_STANDARD.encode(bytes) })
}

fn package_files(build: &str) -> Vec<Value> {
    let start =
        [file("package.json", "{}"), file("src/build.txt", format!("{build} 2\n")), file("scripts/asb", "#!/bin/sh\n")];
    start.into_iter().chain(programs("linux-x64", b"program").map(|(path, bytes)| file(&path, bytes))).collect()
}

/// The package of the build `b`, with a change.
fn package_of(change: Value) -> Value {
    let mut package = json!({ "api": 1, "version": "1.26.0", "build": build("b"), "builtAtMs": 2000, "files": package_files(&build("b")) });
    package.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
    package
}

type Package = LocalFuture<Result<Lossless, GroupError>>;

fn fetched(package: Value) -> Package {
    ready(Ok(package.into()))
}

fn refusal(message: &str) -> GroupError {
    GroupError { status_code: 409, message: message.into(), suggestion: None }
}

fn failed(message: &str) -> UpdateStatus {
    UpdateStatus { error: message.into(), ..UpdateStatus::not_finished() }
}

/// An install whose updater does not run.
pub struct Updater {
    pub folder: TempDir,
    pub asb: AsbVersion,
    root: String,
    env: Env,
    pub directory: String,
    pub clock: Arc<AtomicI64>,
    pub logs: Rc<RefCell<Vec<String>>>,
    pub started: Rc<RefCell<Vec<UpdaterCommand>>>,
    pub exits: Rc<RefCell<Vec<oneshot::Sender<Option<i32>>>>>,
    pub can_start: Rc<Cell<bool>>,
}

impl Updater {
    pub fn new(asb: AsbVersion, root: &str, env: Env) -> Self {
        let folder = short_folder();
        Self {
            directory: at(&folder, "update"),
            folder,
            asb,
            root: root.into(),
            env,
            clock: Arc::new(AtomicI64::new(1_000_000)),
            logs: Rc::default(),
            started: Rc::default(),
            exits: Rc::default(),
            can_start: Rc::new(true.into()),
        }
    }

    pub fn user(asb: AsbVersion) -> Self {
        Self::new(asb, USER_ROOT, env(&[("ASB_INSTALLED_LAUNCHER", LAUNCHER)]))
    }

    pub fn options(&self, asb: AsbVersion) -> UpdateOptions {
        let (clock, logs) = (self.clock.clone(), self.logs.clone());
        let (started, exits, can_start) = (self.started.clone(), self.exits.clone(), self.can_start.clone());
        UpdateOptions {
            directory: self.directory.clone(),
            systems: at(&self.folder, "systems"),
            system: "linux-x64".into(),
            pid: 77,
            now: Arc::new(move || clock.load(Ordering::Relaxed)),
            log: Box::new(move |line| logs.borrow_mut().push(line.to_owned())),
            start: Box::new(move |command| {
                started.borrow_mut().push(command.clone());
                fs::write(&command.output, "")?;
                set_mode(&command.output, 0o600)?;
                if !can_start.get() {
                    return Err(io::Error::other("spawn updater EACCES"));
                }
                let (exit, ended) = oneshot::channel();
                exits.replace(vec![exit]);
                Ok(Box::pin(async {
                    match ended.await {
                        Ok(code) => code,
                        Err(_) => std::future::pending().await,
                    }
                }))
            }),
            ..UpdateOptions::new(asb, &self.root, &self.env, Platform::Linux, &at(&self.folder, "home"))
        }
    }

    pub fn update(&self) -> MachineUpdate {
        MachineUpdate::new(self.options(self.asb.clone()))
    }

    /// The updater of now ends.
    pub fn exit(&self, code: Option<i32>) {
        for exit in self.exits.take() {
            exit.send(code).unwrap();
        }
    }

    /// The text without the temporary folder.
    pub fn shown(&self, text: &str) -> String {
        text.replace(self.folder.path().to_str().unwrap(), "<folder>")
    }

    /// The text of a state file, or `null`.
    pub fn file(&self, name: &str) -> Lossless {
        let text = fs::read_to_string(format!("{}/{name}", self.directory));
        text.map_or(Lossless::Null, |text| Lossless::String(units(&self.shown(&text))))
    }

    fn names(&self) -> Vec<String> {
        crate::support::names(&self.directory)
    }
}

#[test]
fn only_a_per_user_install_and_a_global_npm_install_can_update_themselves() {
    let launcher = env(&[("ASB_INSTALLED_LAUNCHER", LAUNCHER)]);
    let none = Env::new();
    assert_eq!(install_kind(USER_ROOT.trim_end_matches('/'), &launcher), Ok(InstallKind::User));
    assert_eq!(install_kind("/usr/lib/node_modules/agent-switch-board", &none), Ok(InstallKind::Npm));
    let windows = r"C:\Users\a\AppData\Roaming\npm\node_modules\agent-switch-board";
    assert_eq!(install_kind(windows, &none), Ok(InstallKind::Npm));
    let system = env(&[("ASB_INSTALLED_LAUNCHER", LAUNCHER), ("ASB_SYSTEM_INSTALL", "1")]);
    assert_eq!(install_kind("/usr/lib/asb", &system), Err("Update ASB with your package manager."));
    for root in ["/home/a/ASB", "/home/a/asb-1.26.0"] {
        assert_eq!(install_kind(root, &none), Err(SOURCE_FOLDER));
    }
}

/// An install of the release `1.26.0` in this folder, with these runtime files.
pub fn install(folder: &Path, asb: &AsbVersion, files: &[&str], programs: &[(String, Vec<u8>)]) -> String {
    let root = at(folder, "asb/releases/1.26.0");
    let write = |file: &str, bytes: &[u8]| {
        let file = Path::new(&root).join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    };
    for file in files {
        let source = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../");
        write(file, &fs::read(format!("{source}{file}")).unwrap());
    }
    write("src/build.txt", format!("{} 2\n", asb.build).as_bytes());
    for (file, bytes) in programs {
        write(file, bytes);
    }
    root
}

pub async fn package_reply(update: &MachineUpdate, query: &[(&str, &str)]) -> TextReply {
    let query = query.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
    update.package(query).await.unwrap()
}

#[test]
fn a_package_has_every_runtime_file_and_the_target_writes_the_same_bytes_with_the_execute_bits() {
    run(async {
        let updater = Updater::user(own());
        let packed = programs("linux-x64", b"the new program");
        let root = install(updater.folder.path(), &newer(), &RUNTIME_FILES, &packed);
        let sender = MachineUpdate::new(UpdateOptions { root: root.clone(), ..updater.options(newer()) });
        let reply = package_reply(&sender, &[("system", "linux-x64")]).await;
        assert_eq!((reply.status, &*reply.etag), (200, ""));
        let package = js::parse(&reply.body).unwrap();
        assert_eq!(
            package.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["api", "version", "build", "builtAtMs", "files"]
        );
        assert_eq!(
            json!([package["api"], package["version"], package["build"], package["builtAtMs"]]),
            json!([1, "1.26.0", build("b"), 2000])
        );
        let sent = package["files"].as_array().unwrap().iter().map(|file| file["path"].as_str().unwrap());
        let wanted: Vec<&str> =
            RUNTIME_FILES.into_iter().chain(["programs/sha256.json", "programs/linux-x64.tar.gz"]).collect();
        // `REQUIRED_FILES` of the builds e043179 and ecd0d23 of 2.0.0, which must take the package of this build.
        for required in ["package.json", "src/build.txt", "scripts/asb-package.mjs"] {
            assert!(wanted.contains(&required), "{required}");
        }
        assert_eq!(sent.collect::<Vec<_>>(), wanted);

        // What was in the folder goes away.
        let folder = format!("{}/{}/package", updater.directory, build("b"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(format!("{folder}/old-file"), "old").unwrap();
        updater.update().start(fetched(package)).await.unwrap();
        assert!(!fs::exists(format!("{folder}/old-file")).unwrap());
        for file in wanted {
            let (written, source) = (format!("{folder}/{file}"), format!("{root}/{file}"));
            assert!(fs::read(&written).unwrap() == fs::read(source).unwrap(), "{file}");
            assert_eq!(mode_of(&written), if executable(file) { 0o755 } else { 0o644 }, "{file}");
        }
        let program = format!("{}/{}/program/1000000/asb", updater.directory, build("b"));
        assert_eq!((fs::read(&program).unwrap(), mode_of(&program)), (b"the new program".to_vec(), 0o755));
    });
}

fn mode_of(file: &str) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(&fs::metadata(file).unwrap().permissions()) & 0o777
}

#[test]
fn a_package_with_a_bad_file_name_a_missing_file_another_build_stamp_or_a_bad_program_writes_nothing() {
    run(async {
        let updater = Updater::user(own());
        let update = updater.update();
        let files = package_files(&build("b"));
        let plus = |file: Value| json!({ "files": files.iter().cloned().chain([file]).collect::<Vec<_>>() });
        let mut bad = vec![
            json!({ "files": null }),
            json!({ "files": files[1..] }),
            json!({ "build": build("c") }),
            plus(json!({ "path": "x", "data": 1 })),
            // No archive, no hash list, another archive than the list says, and an archive with no `asb` program.
            json!({ "files": files.iter().filter(|file| file["path"] != "programs/linux-x64.tar.gz").collect::<Vec<_>>() }),
            json!({ "files": files.iter().filter(|file| file["path"] != "programs/sha256.json").collect::<Vec<_>>() }),
            plus(file("programs/linux-x64.tar.gz", packed(&[("asb", b"another program")]))),
        ];
        let archive = packed(&[("asb-board", b"x")]);
        let mut other = files.clone();
        other.push(file("programs/sha256.json", json!({ "linux-x64": sha256_hex(&archive) }).to_string()));
        other.push(file("programs/linux-x64.tar.gz", archive));
        bad.push(json!({ "files": other }));
        let names = ["../x", "/etc/x", "a//b", "a\\b", "C:x", "", "src/..", "src/a\n"];
        bad.extend(names.map(|name| plus(json!({ "path": name, "data": "" }))));
        for change in bad {
            let text: String = change.to_string().chars().take(200).collect();
            assert_eq!(update.start(fetched(package_of(change))).await, Err(refusal(BAD_PACKAGE)), "{text}");
            assert_eq!(updater.names(), ["state.json"], "{text}");
        }
        assert_eq!(updater.started.borrow().len(), 0);
    });
}

#[test]
fn a_package_is_written_in_its_own_order_so_the_log_names_its_first_bad_file() {
    run(async {
        let updater = Updater::user(own());
        // Each name is a folder and then a file. The later pair is the first in the alphabet.
        let bad = ["z/y", "z", "a/y", "a"].map(|path| file(path, ""));
        let files: Vec<_> = package_files(&build("b")).into_iter().chain(bad).collect();
        let error = updater.update().start(fetched(package_of(json!({ "files": files })))).await.unwrap_err();
        assert_eq!(error.message, units("ASB cannot save or start the new version."));
        let [line] = &updater.logs.take()[..] else { panic!("one line") };
        let expected = format!(
            "ASB cannot start its update: EISDIR: illegal operation on a directory, open '<folder>/update/{}/package/z'",
            build("b")
        );
        assert_eq!(updater.shown(line), expected);
    });
}

#[test]
fn an_update_saves_the_package_and_its_state_starts_the_detached_updater_and_runs_one_at_a_time() {
    run(async {
        let updater = Updater::user(own());
        let update = updater.update();
        assert_eq!(update.state().await, UpdateStatus::default());
        let (send, sent) = oneshot::channel::<Value>();
        let first = update.start(Box::pin(async { Ok(sent.await.unwrap().into()) }));
        settle().await;
        assert_eq!(update.state().await, UpdateStatus::running());
        let runs = Err(refusal("An update runs already."));
        assert_eq!(update.start(fetched(package_of(json!({})))).await, runs);
        send.send(package_of(json!({}))).unwrap();
        first.await.unwrap();
        let state = json!({ "schema": 1, "state": "running", "build": build("b"), "from": build("a"), "startedAtMs": 1_000_000, "error": "" });
        let saved = fs::read_to_string(format!("{}/state.json", updater.directory)).unwrap();
        assert_eq!(saved, js::stringify(&state) + "\n");
        let [command] = &updater.started.take()[..] else { panic!("one start") };
        assert_eq!(command.program, format!("{}/{}/program/1000000/asb", updater.directory, build("b")));
        let plan = json!({ "kind": "user", "root": USER_ROOT.trim_end_matches('/'), "launcher": LAUNCHER, "directory": updater.directory,
            "build": build("b"), "from": build("a"), "pid": 77 });
        assert_eq!(command.args, ["asb-update".to_owned(), js::stringify(&plan)]);
        assert_eq!(command.env, env(&[("ASB_INSTALLED_LAUNCHER", LAUNCHER)]));
        assert_eq!(command.folder, at(&updater.folder, "home"));
        assert_eq!(command.output, format!("{}/update.log", updater.directory));
        assert_eq!(update.start(fetched(package_of(json!({})))).await, runs);
        // The updater writes its own result. One that crashes gives a failure at once.
        updater.exit(Some(1));
        until("the failure", || text_of(&updater.file("state.json")).contains("failed")).await;
        assert_eq!(update.state().await, UpdateStatus::not_finished());
    });
}

#[test]
fn an_update_never_goes_to_an_equal_or_older_build_and_a_failure_keeps_a_plain_error() {
    run(async {
        let updater = Updater::user(own());
        let update = updater.update();
        for change in [
            json!({ "build": build("a") }),
            json!({ "builtAtMs": 500 }),
            json!({ "version": "1.25.0" }),
            json!({ "builtAtMs": 1000 }),
        ] {
            let newest = refusal("This machine has the newest version.");
            assert_eq!(update.start(fetched(package_of(change))).await, Err(newest));
        }
        assert_eq!(update.state().await, UpdateStatus::default());
        let secret = GroupError { status_code: 500, ..refusal("/secret/path") };
        assert_eq!(update.start(ready(Err(secret))).await, Err(refusal(NOT_STARTED)));
        assert_eq!(update.state().await, failed(NOT_STARTED));
        assert_eq!(*updater.logs.borrow(), ["ASB cannot start its update: /secret/path"]);
        assert_eq!(update.start(fetched(json!({ "build": "../x" }))).await, Err(refusal(BAD_PACKAGE)));
        assert_eq!((updater.started.borrow().len(), updater.names()), (0, vec!["state.json".to_owned()]));
        let source = Updater::new(own(), "/home/a/ASB", Env::new());
        let source = source.update();
        assert_eq!(source.start(fetched(package_of(json!({})))).await, Err(refusal(SOURCE_FOLDER)));
        let none = Updater::user(AsbVersion { build: String::new(), ..own() });
        assert_eq!(package_reply(&none.update(), &[("system", "linux-x64")]).await.status, 409);
    });
}

/// 1.26.0 writes no program, so this start works there.
#[test]
fn the_same_build_starts_again_while_the_program_of_its_first_updater_still_runs() {
    run(async {
        let updater = Updater::user(own());
        let update = updater.update();
        let mut files = package_files(&build("b"));
        files.truncate(3);
        files.extend(programs("linux-x64", &fs::read("/bin/sh").unwrap()).map(|(path, bytes)| file(&path, bytes)));
        let package = package_of(json!({ "files": files }));
        update.start(fetched(package.clone())).await.unwrap();
        let mut first = std::process::Command::new(&updater.started.borrow()[0].program);
        let first = first.args(["-c", "echo runs; read -r line"]).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut first = first.spawn().unwrap();
        let mut line = [0; 5];
        first.stdout.take().unwrap().read_exact(&mut line).unwrap();

        updater.clock.fetch_add(600_000, Ordering::Relaxed);
        assert_eq!(update.state().await, UpdateStatus::not_finished());
        update.start(fetched(package)).await.unwrap();
        assert_eq!(update.state().await, UpdateStatus::running());
        assert_eq!((updater.started.borrow().len(), updater.logs.take()), (2, vec![]));
        assert!(first.try_wait().unwrap().is_none());
        drop(first.stdin.take());
        first.wait().unwrap();
        // Only the program of the last start stays.
        assert_eq!(crate::support::names(format!("{}/{}/program", updater.directory, build("b"))), ["1600000"]);
    });
}

/// COM-006
#[test]
fn the_package_request_names_the_system_of_this_machine() {
    let name = system_name();
    let arch = if cfg!(target_arch = "x86_64") { "x64" } else { "arm64" };
    // The C library of the system, from another source than the code: the versions of the functions that its shell uses.
    let has_glibc = fs::read("/bin/sh").unwrap().windows(8).any(|bytes| bytes == b"GLIBC_2.");
    assert_eq!(name, format!("linux-{arch}{}", if has_glibc { "" } else { "-musl" }));
    assert!(program_system(&name).is_some());
    for (start, is_musl) in [
        (&b"\x7fELF\x02\0\0/lib/ld-musl-x86_64.so.1\0"[..], true),
        (b"\x7fELF\x02\0\0/lib64/ld-linux-x86-64.so.2\0", false),
        (b"#!/lib/ld-musl-x86_64.so.1", false),
        (b"", false),
    ] {
        assert_eq!(is_musl_program(start), is_musl, "{}", start.escape_ascii());
    }
}

fn save(updater: &Updater, state: &str, error: &str) {
    let state =
        json!({ "state": state, "build": build("b"), "from": build("a"), "startedAtMs": 1_000_000, "error": error });
    write_update_state(&updater.directory, &state.into()).unwrap();
}

#[test]
fn the_saved_state_has_a_10_min_limit_an_own_failure_and_is_idle_with_another_build() {
    run(async {
        let updater = Updater::user(own());
        let update = updater.update();
        save(&updater, "running", "");
        assert_eq!(update.state().await, UpdateStatus::running());
        let next = MachineUpdate::new(updater.options(newer()));
        assert_eq!(next.state().await, UpdateStatus::default());
        updater.clock.fetch_add(600_000, Ordering::Relaxed);
        assert_eq!(update.state().await, UpdateStatus::not_finished());
        save(&updater, "failed", "The installation failed.");
        assert_eq!(update.state().await, failed("The installation failed."));
        save(&updater, "done", "");
        assert_eq!(update.state().await, UpdateStatus::default());
    });
}

#[test]
fn the_first_engine_of_an_updated_build_updates_asb_bridge_one_time() {
    run(async {
        let updater = Updater::user(own());
        let runs = Rc::new(Cell::new(0));
        let refresh = || {
            let runs = runs.clone();
            async move {
                runs.set(runs.get() + 1);
                Ok(())
            }
        };
        let next = || MachineUpdate::new(updater.options(newer()));
        next().refresh_bridge(refresh()).await.unwrap();
        save(&updater, "running", "");
        updater.update().refresh_bridge(refresh()).await.unwrap();
        assert_eq!(runs.get(), 0);
        next().refresh_bridge(refresh()).await.unwrap();
        next().refresh_bridge(refresh()).await.unwrap();
        assert_eq!(runs.get(), 1);
        // An error of the refresh goes to the caller, and the refresh does not run again.
        fs::remove_file(format!("{}/history.json", updater.directory)).unwrap();
        let error = HttpError::new(500, "x");
        assert_eq!(next().refresh_bridge(async { Err(error) }).await.unwrap_err().message, "x");
        next().refresh_bridge(refresh()).await.unwrap();
        assert_eq!(runs.get(), 1);
    });
}
