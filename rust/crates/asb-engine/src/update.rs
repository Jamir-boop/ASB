//! Updates this ASB from another machine of the group: the package that goes between members, the saved update state, the start of the detached updater,
//! and the programs for the other machines (`src/machine-update.mjs`; C-11 of the allowed differences). `group::version` has the compare rule.

use std::cell::Cell;
use std::fs::File;
use std::io;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use asb_core::folder::{is_file, is_folder, read_dir_sorted};
use asb_core::js::{self, Lossless, Units};
use asb_core::machine_group::{AsbVersion, object, text, text_of};
use asb_core::machine_update::{
    PROGRAM_HASHES, PROGRAM_SYSTEMS, PROGRAMS_FOLDER, UPDATER_COMMAND, archive_hash, program_archive, program_system,
    read_update_file, read_update_state, sha256_hex, systems_dir, unpack_program, write_update_file,
    write_update_state,
};
use asb_core::package_files::{RUNTIME_FILES, executable, own_program_name, safe_relative_file};
use asb_core::path::{basename, dirname, join};
use asb_core::platform::{Env, Platform, env_text};
use asb_core::platform_paths::state_dir;
use asb_core::process::start_with;
use asb_core::program::log_error;
use asb_core::resume::detach;
use asb_core::runtime_text::{SystemCall as _, read_file, spawn_message, uninterrupted};
use asb_core::safe_file::{create_dir, create_private_dir, remove_all, set_mode, write_atomic};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::json;
use tokio::process::Command;
use tokio::task::spawn_local;
use tokio::time::sleep;

use crate::HttpError;
use crate::gateway::TextReply;
use crate::group::version::{
    MAX_PACKAGE_BYTES, NEWEST, UPDATE_MS, UPDATE_RUNS, UpdateState, UpdateStatus, newer_asb, system_name,
};
use crate::group::{FetchPackage, GroupError, GroupUpdater, MemberClient, PeerCall, PollerState};
use crate::relay::RelayGroup;
use crate::tasks::{blocking, run_to_end};
use crate::usage::{Clock, LocalFuture};

const REQUIRED_FILES: [&str; 3] = ["package.json", "src/build.txt", "scripts/asb-package.mjs"];
const BAD_PACKAGE: &str = "The other machine sent a package that ASB cannot use.";
const NOT_STARTED: &str = "ASB cannot save or start the new version.";
const NO_BUILD: &str = "The other machine has no ASB build record, so it cannot send an update.";
// The next texts are on the boards of both machines, so they say which machine they are about.
const NO_SYSTEM: &str = "The machine that gets this update has an ASB that cannot change to ASB 2 by itself. Install ASB 2.0.0 there by hand.";
const UNKNOWN_SYSTEM: &str = "ASB has no programs for the system of the machine that gets this update.";
const NOT_YET: &str = "The machine that sends this update does not have the programs for the system of the machine that gets it. Try again in some minutes.";
const TRIED_BUILDS: usize = 50;
const PACKAGE_MS: u64 = 60_000;

/// How this ASB was installed, and so how it can update itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// By the installer of ASB, for one user.
    User,
    Npm,
}

impl InstallKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Npm => "npm",
        }
    }
}

/// How the ASB in this folder was installed, or the reason why it cannot update itself.
pub fn install_kind(root: &str, env: &Env) -> Result<InstallKind, &'static str> {
    static NPM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\\/]node_modules[\\/]agent-switch-board$").expect("a constant pattern"));
    static USER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\\/]asb[\\/]releases[\\/][0-9]+\.[0-9]+\.[0-9]+$").expect("a constant pattern"));
    if env_text(env, "ASB_SYSTEM_INSTALL") == "1" {
        Err("Update ASB with your package manager.")
    } else if NPM.is_match(root) {
        Ok(InstallKind::Npm)
    } else if USER.is_match(root) && !env_text(env, "ASB_INSTALLED_LAUNCHER").is_empty() {
        Ok(InstallKind::User)
    } else {
        Err("This ASB runs from a source folder.")
    }
}

/// `Buffer.from(text, 'base64')`: both alphabets, a bad character is skipped, and `=` is the end. Node.js reads only the low byte of each unit.
fn decode_base64(text: &Units) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0_u32, 0);
    for unit in text.as_slice() {
        let digit = match *unit as u8 {
            letter @ b'A'..=b'Z' => letter - b'A',
            letter @ b'a'..=b'z' => letter - b'a' + 26,
            letter @ b'0'..=b'9' => letter - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        bits = bits << 6 | u32::from(digit);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    bytes
}

fn write_file(file: &str, bytes: &[u8], mode: u32) -> io::Result<()> {
    create_dir(dirname(file), 0o777)?;
    asb_core::safe_file::write_file(file, bytes, mode)?;
    set_mode(file, mode)
}

fn refuse(message: &str) -> GroupError {
    HttpError::new(409, message).into()
}

/// An error with no text for the user.
fn internal(message: impl Into<String>) -> GroupError {
    HttpError::new(500, message).into()
}

fn failed(error: &io::Error) -> GroupError {
    internal(error.to_string())
}

/// The files of a package, by their relative paths, and the `asb` program for this system.
struct Package {
    /// In the order of the package, as 1.26.0 writes them: the error of a bad package names the first bad file.
    files: IndexMap<String, Vec<u8>>,
    program: Vec<u8>,
}

impl Package {
    /// `None` when ASB cannot use it. Nothing is written before all checks.
    fn read(value: &Lossless, build: &str, system: &str) -> Option<Self> {
        let files = Self::files_of(value)?;
        let stamp = files.get("src/build.txt")?.split(|byte| *byte == b' ').next()?;
        if REQUIRED_FILES.iter().any(|file| !files.contains_key(*file)) || stamp != build.as_bytes() {
            return None;
        }
        let system = program_system(system)?;
        let archive = files.get(&program_archive(system))?;
        if archive_hash(files.get(PROGRAM_HASHES)?, system)? != sha256_hex(archive) {
            return None;
        }
        let program = unpack_program(archive, program_name(system)).ok()?;
        Some(Self { files, program })
    }

    fn files_of(value: &Lossless) -> Option<IndexMap<String, Vec<u8>>> {
        let Some(Lossless::Array(items)) = value.get("files") else { return Some(IndexMap::new()) };
        let file = |item: &Lossless| {
            let path = text_of(item.get("path")).filter(|path| safe_relative_file(path))?;
            let Some(Lossless::String(data)) = item.get("data") else { return None };
            Some((path, decode_base64(data)))
        };
        items.iter().map(file).collect()
    }

    fn write(&self, folder: &str) -> io::Result<()> {
        remove_all(folder)?;
        for (file, bytes) in &self.files {
            write_file(&join(&[folder, file]), bytes, if executable(file) { 0o755 } else { 0o644 })?;
        }
        Ok(())
    }
}

/// The name of the updater program in the archive of a system.
fn program_name(system: &str) -> &'static str {
    own_program_name(system, cfg!(target_env = "musl"))
}

/// The start of the updater.
#[derive(Clone, Debug)]
pub struct UpdaterCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: Env,
    /// The home folder.
    pub folder: String,
    /// stdout and stderr go to this file.
    pub output: String,
}

/// `spawn` with `detached: true` and `windowsHide: true`. The result is the exit code; `None` when a signal ended the updater.
pub fn start_updater(updater: &UpdaterCommand) -> io::Result<LocalFuture<Option<i32>>> {
    let mut options = File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let output = uninterrupted(|| options.open(&updater.output)).with_path("open", &updater.output)?;
    let mut command = Command::new(&updater.program);
    command.args(&updater.args).env_clear().envs(&updater.env);
    // Node.js takes an empty `HOME` as "no folder", so the updater starts in the folder of the engine.
    if !updater.folder.is_empty() {
        command.current_dir(&updater.folder);
    }
    command.stdin(Stdio::null()).stdout(output.try_clone()?).stderr(output);
    detach(command.as_std_mut());
    let mut child = start_with(&mut command, Command::as_std_mut, Command::spawn)
        .map_err(|error| io::Error::new(error.kind(), spawn_message(&error, &updater.program)))?;
    Ok(Box::pin(async move { child.wait().await.ok().and_then(|status| status.code()) }))
}

/// Starts the updater: `start_updater` outside tests.
pub type StartUpdater = Box<dyn Fn(&UpdaterCommand) -> io::Result<LocalFuture<Option<i32>>>>;

/// The settings of the updater. `new` has the values of the engine; tests change single members.
pub struct UpdateOptions {
    pub asb: AsbVersion,
    /// The folder of the ASB package.
    pub root: String,
    /// The folder of the saved state and the downloads.
    pub directory: String,
    /// `machine_update::systems_dir`
    pub systems: String,
    /// The system of this machine, as in the package request.
    pub system: String,
    /// The files of a package without its programs.
    pub files: &'static [&'static str],
    pub env: Env,
    pub home: String,
    pub pid: u32,
    pub now: Clock,
    pub log: Box<dyn Fn(&str)>,
    pub start: StartUpdater,
    /// The waits before the first request for the programs of the other systems, and after a round with a failure. The members are not known at the
    /// start of the engine.
    pub systems_wait_ms: [u64; 2],
}

impl UpdateOptions {
    pub fn new(asb: AsbVersion, root: &str, env: &Env, platform: Platform, home: &str) -> Self {
        Self {
            asb,
            root: root.to_owned(),
            directory: join(&[&state_dir(env, platform, home), "update"]),
            systems: systems_dir(env, platform, home),
            system: system_name(),
            files: &RUNTIME_FILES,
            env: env.clone(),
            home: home.to_owned(),
            pid: std::process::id(),
            now: Arc::new(js::now_ms),
            log: Box::new(log_error),
            start: Box::new(start_updater),
            systems_wait_ms: [60_000, 600_000],
        }
    }
}

struct Inner {
    options: UpdateOptions,
    kind: Result<InstallKind, &'static str>,
    /// Only the engine writes this file: the builds that the automatic update tried, and the build that already updated ASB Bridge.
    history_file: String,
    is_downloading: Cell<bool>,
}

/// The updater of this install. A clone is the same one.
#[derive(Clone)]
pub struct MachineUpdate(Rc<Inner>);

/// The items of `[...history.tried || []]`: a text gives its characters. `None` for another value, which is no list.
fn tried_builds(history: &Lossless) -> Option<Vec<Lossless>> {
    match history.get("tried") {
        Some(Lossless::Array(tried)) => Some(tried.clone()),
        Some(Lossless::String(tried)) => {
            let characters = char::decode_utf16(tried.as_slice().iter().copied()).map(|character| match character {
                Ok(character) => text(character.encode_utf8(&mut [0; 4])),
                Err(half) => Units::from(vec![half.unpaired_surrogate()]).into(),
            });
            Some(characters.collect())
        }
        Some(Lossless::Bool(true) | Lossless::Object(_)) => None,
        Some(Lossless::Number(number)) if *number != 0.0 => None,
        _ => Some(Vec::new()),
    }
}

/// `{ ...value, [key]: field }`
fn with(value: Lossless, name: &str, field: Lossless) -> Lossless {
    match value {
        Lossless::Object(mut entries) => {
            entries.insert(Units::from(name), field);
            Lossless::Object(entries)
        }
        _ => object([(name, field)]),
    }
}

impl MachineUpdate {
    pub fn new(options: UpdateOptions) -> Self {
        let root = options.root.trim_end_matches(['/', '\\']).to_owned();
        let kind = install_kind(&root, &options.env);
        let history_file = join(&[&options.directory, "history.json"]);
        let options = UpdateOptions { root, ..options };
        Self(Rc::new(Inner { options, kind, history_file, is_downloading: Cell::default() }))
    }

    async fn read_state(&self) -> Lossless {
        let directory = self.0.options.directory.clone();
        blocking(move || read_update_state(&directory)).await
    }

    async fn write_state(&self, value: Lossless) -> io::Result<()> {
        let directory = self.0.options.directory.clone();
        blocking(move || write_update_state(&directory, &value)).await
    }

    async fn read_history(&self) -> Lossless {
        let file = self.0.history_file.clone();
        blocking(move || read_update_file(&file)).await
    }

    async fn write_history(&self, value: Lossless) -> Result<(), HttpError> {
        let file = self.0.history_file.clone();
        let written = blocking(move || write_update_file(&file, &value)).await;
        written.map_err(|error| HttpError::new(500, error.to_string()))
    }

    async fn saved_state(&self) -> UpdateStatus {
        let options = &self.0.options;
        let saved = self.read_state().await;
        let state = text_of(saved.get("state")).unwrap_or_default();
        // With another build than `from`, the update ended, or a person installed ASB.
        if saved.get("from") != Some(&text(&options.asb.build)) || !matches!(&*state, "running" | "failed") {
            return UpdateStatus::default();
        }
        if state == "failed" {
            return match saved.get("error") {
                Some(Lossless::String(error)) if !error.is_empty() => {
                    UpdateStatus { state: UpdateState::Failed, error: error.clone() }
                }
                _ => UpdateStatus::not_finished(),
            };
        }
        let started = saved.get("startedAtMs").map_or(f64::NAN, |time| js::number_of(&time.to_value()));
        let runs = (options.now)() as f64 - started < UPDATE_MS as f64;
        if runs { UpdateStatus::running() } else { UpdateStatus::not_finished() }
    }

    /// Gets the package from a member, saves it, and starts the updater. One update runs at a time.
    async fn install(&self, fetch_package: FetchPackage) -> Result<(), GroupError> {
        if let Err(refusal) = self.0.kind {
            return Err(refuse(refusal));
        }
        if self.0.is_downloading.replace(true) {
            return Err(refuse(UPDATE_RUNS));
        }
        let result = self.download(fetch_package).await;
        self.0.is_downloading.set(false);
        result
    }

    async fn download(&self, fetch_package: FetchPackage) -> Result<(), GroupError> {
        let options = &self.0.options;
        let started_at_ms = (options.now)();
        if self.saved_state().await.is_running() {
            return Err(refuse(UPDATE_RUNS));
        }
        let mut build = String::new();
        let Err(error) = self.save_and_start(fetch_package, &mut build, started_at_ms).await else { return Ok(()) };
        let message = if error.status_code == 500 {
            (options.log)(&format!("ASB cannot start its update: {}", error.message.to_string_lossy()));
            NOT_STARTED.into()
        } else {
            error.message
        };
        if message != NEWEST.into() {
            let state = self.state_value(
                ["state", "build", "from", "startedAtMs", "error"],
                "failed",
                &build,
                started_at_ms,
                &message,
            );
            self.write_state(state).await.map_err(|error| failed(&error))?;
        }
        if !build.is_empty() {
            let folder = join(&[&options.directory, &build]);
            let removed = blocking(move || {
                let removed = remove_all(&folder);
                // Windows deletes no program that runs, and the updater of an earlier start can still run.
                if cfg!(windows) && is_folder(&join(&[&folder, "program"])) { Ok(()) } else { removed }
            });
            removed.await.map_err(|error| failed(&error))?;
        }
        Err(GroupError { message, ..refuse("") })
    }

    /// A saved state with its keys in this order.
    fn state_value(&self, keys: [&str; 5], state: &str, build: &str, started_at_ms: i64, error: &Units) -> Lossless {
        object(keys.map(|key| {
            let value = match key {
                "state" => text(state),
                "build" => text(build),
                "from" => text(&self.0.options.asb.build),
                "startedAtMs" => Lossless::Number(started_at_ms as f64),
                _ => error.clone().into(),
            };
            (key, value)
        }))
    }

    async fn save_and_start(
        &self,
        fetch_package: FetchPackage,
        saved_build: &mut String,
        started_at_ms: i64,
    ) -> Result<(), GroupError> {
        let options = &self.0.options;
        let value = fetch_package.await?;
        let is_build =
            |build: &String| build.len() == 40 && build.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        let build = text_of(value.get("build")).filter(is_build).ok_or_else(|| refuse(BAD_PACKAGE))?;
        saved_build.clone_from(&build);
        // The member can have another build than in its last hello.
        if !newer_asb(&version_of(&value, &build), &options.asb) {
            return Err(refuse(NEWEST));
        }
        let (directory, system) = (options.directory.clone(), options.system.clone());
        let updater = blocking(move || {
            create_private_dir(&directory).map_err(|error| failed(&error))?;
            let package = Package::read(&value, &build, &system).ok_or_else(|| refuse(BAD_PACKAGE))?;
            let folder = join(&[&directory, &build]);
            // The program of the new package runs, and outside the folder that the install replaces.
            let programs = join(&[&folder, "program"]);
            let program = join(&[&programs, &started_at_ms.to_string(), program_name(&system)]);
            package.write(&join(&[&folder, "package"])).map_err(|error| failed(&error))?;
            // The updater of an earlier start can still run. Linux writes to no program that runs, and Windows does not delete one, so each start has
            // its own folder.
            let _ = remove_all(&programs);
            write_file(&program, &package.program, 0o755).map_err(|error| failed(&error))?;
            Ok::<_, GroupError>(program)
        });
        let program = updater.await?;
        let keys = ["state", "build", "from", "startedAtMs", "error"];
        let state = self.state_value(keys, "running", saved_build, started_at_ms, &"".into());
        self.write_state(state).await.map_err(|error| failed(&error))?;
        self.launch(program, saved_build, started_at_ms)
    }

    fn launch(&self, program: String, build: &str, started_at_ms: i64) -> Result<(), GroupError> {
        let options = &self.0.options;
        let kind = self.0.kind.map_err(refuse)?;
        let launcher = if kind == InstallKind::User { env_text(&options.env, "ASB_INSTALLED_LAUNCHER") } else { "" };
        let plan = json!({
            "kind": kind.name(), "root": options.root, "launcher": launcher, "directory": options.directory, "build": build,
            "from": options.asb.build, "pid": options.pid,
        });
        let updater = UpdaterCommand {
            program,
            args: vec![UPDATER_COMMAND.to_owned(), js::stringify(&plan)],
            env: options.env.clone(),
            folder: options.home.clone(),
            output: join(&[&options.directory, "update.log"]),
        };
        let exit = (options.start)(&updater).map_err(|error| failed(&error))?;
        let (update, build) = (self.clone(), build.to_owned());
        // An updater that ends before its restart of this engine, without a result: no 10 min wait for the failure.
        spawn_local(async move {
            if exit.await == Some(0) || update.read_state().await.get("state") != Some(&text("running")) {
                return;
            }
            let keys = ["state", "error", "build", "from", "startedAtMs"];
            let error = UpdateStatus::not_finished().error;
            let _ = update.write_state(update.state_value(keys, "failed", &build, started_at_ms, &error)).await;
        });
        Ok(())
    }

    /// Runs `refresh` one time in the first engine of a new build that came from an update.
    pub async fn refresh_bridge(&self, refresh: impl Future<Output = Result<(), HttpError>>) -> Result<(), HttpError> {
        let build = text(&self.0.options.asb.build);
        let saved = self.read_state().await;
        let history = self.read_history().await;
        let is_state = |state| saved.get("state") == Some(&text(state));
        if build == text("")
            || saved.get("build") != Some(&build)
            || !(is_state("running") || is_state("done"))
            || history.get("bridge") == Some(&build)
        {
            return Ok(());
        }
        self.write_history(with(history, "bridge", build)).await?;
        refresh.await
    }

    /// The archive of a system on this machine: in the package, or in the folder of the archives that came later.
    fn archive_file(root: &str, systems: &str, build: &str, system: &str) -> Option<String> {
        let archive = program_archive(system);
        let places = [join(&[root, &archive]), join(&[systems, build, basename(&archive)])];
        places.into_iter().find(|file| is_file(file))
    }

    /// The reply of `GET /peer/v1/package?system=<name>`: the files of this ASB with the programs for this system.
    async fn send_package(&self, system: Option<String>) -> Result<TextReply, HttpError> {
        let options = &self.0.options;
        let reply = |status, body| Ok(TextReply { status, etag: String::new(), body });
        let refused = |status, message: &str| reply(status, js::stringify(&json!({ "error": message })));
        if options.asb.build.is_empty() {
            return refused(409, NO_BUILD);
        }
        let Some(system) = system else { return refused(409, NO_SYSTEM) };
        if !is_system_name(&system) {
            return refused(400, "Invalid system.");
        }
        let Some(system) = program_system(&system) else { return refused(409, UNKNOWN_SYSTEM) };
        let (asb, root, systems) = (options.asb.clone(), options.root.clone(), options.systems.clone());
        let files = options.files;
        let body = blocking(move || {
            let archive = Self::archive_file(&root, &systems, &asb.build, system);
            archive.map(|archive| package_text(&asb, &root, files, system, &archive)).transpose()
        });
        match body.await {
            Ok(Some(body)) => reply(200, body),
            Ok(None) => refused(409, NOT_YET),
            Err(error) => Err(HttpError::new(500, error.to_string())),
        }
    }

    /// Gets the programs of the other systems from the members with the same build, so that this machine can update each member too. It starts no update,
    /// changes no update state, and writes a failure only to the log.
    pub fn keep_systems(&self, group: Rc<dyn RelayGroup>, client: Rc<dyn MemberClient>) {
        let update = self.clone();
        spawn_local(async move {
            let options = &update.0.options;
            let mut last_error = String::new();
            let mut wait_ms = options.systems_wait_ms[0];
            loop {
                sleep(Duration::from_millis(wait_ms)).await;
                wait_ms = options.systems_wait_ms[1];
                let Some(missing) = update.missing_systems().await else { return };
                if missing.is_empty() {
                    return update.remove_old_systems().await;
                }
                let mut is_complete = true;
                for (system, hash) in missing {
                    let mut is_there = false;
                    let is_same = |member: &PollerState| {
                        let version = member.member.known_version();
                        member.is_online && version.version == options.asb.version && version.build == options.asb.build
                    };
                    for member in group.members().into_iter().filter(is_same) {
                        match update.fetch_system(&*group, &*client, &member, system, &hash).await {
                            Ok(found) => is_there = found,
                            Err(error) => {
                                let name = &member.member.name;
                                let line = format!("ASB cannot get the programs for {system} from {name}: {error}");
                                if line != last_error {
                                    (options.log)(&line);
                                    last_error = line;
                                }
                            }
                        }
                        if is_there {
                            break;
                        }
                    }
                    is_complete &= is_there;
                }
                if is_complete {
                    return update.remove_old_systems().await;
                }
            }
        });
    }

    /// The systems whose archive is not on this machine, with the hash of the archive. `None`: this ASB has no build record or no packed programs.
    async fn missing_systems(&self) -> Option<Vec<(&'static str, String)>> {
        let UpdateOptions { asb, root, systems, .. } = &self.0.options;
        let (build, root, systems) = (asb.build.clone(), root.clone(), systems.clone());
        blocking(move || {
            let hashes = read_file(join(&[&root, PROGRAM_HASHES])).ok().filter(|_| !build.is_empty())?;
            let is_missing = |system: &&str| Self::archive_file(&root, &systems, &build, system).is_none();
            let hash = |system| Some((system, archive_hash(&hashes, system)?));
            Some(PROGRAM_SYSTEMS.into_iter().filter(is_missing).filter_map(hash).collect())
        })
        .await
    }

    /// `false`: the member does not have it.
    async fn fetch_system(
        &self,
        group: &dyn RelayGroup,
        client: &dyn MemberClient,
        member: &PollerState,
        system: &'static str,
        hash: &str,
    ) -> Result<bool, String> {
        let options = &self.0.options;
        let tls = group.tls().await.map_err(|error| error.message)?;
        let call = member.call(&format!("/peer/v1/package?system={system}"), tls);
        let limits = PeerCall { timeout: Duration::from_millis(PACKAGE_MS), max_bytes: MAX_PACKAGE_BYTES, ..call };
        let reply = client.request(limits).await.map_err(|error| error.message)?;
        match reply.status {
            200 => {}
            409 => return Ok(false),
            status => return Err(format!("HTTP {status}")),
        }
        if reply.body.get("build") != Some(&text(&options.asb.build)) {
            return Err("it has another build".into());
        }
        let folder = join(&[&options.systems, &options.asb.build]);
        let hash = hash.to_owned();
        blocking(move || {
            let archive =
                Package::files_of(&reply.body).and_then(|mut files| files.swap_remove(&program_archive(system)));
            let archive = archive.filter(|archive| sha256_hex(archive) == hash);
            let archive = archive.ok_or("the files are not the ones of this build")?;
            create_private_dir(&folder).map_err(|error| error.to_string())?;
            let file = join(&[&folder, basename(&program_archive(system))]);
            write_atomic(file, &archive, 0o600).map(|()| true).map_err(|error| error.to_string())
        })
        .await
    }

    async fn remove_old_systems(&self) {
        let UpdateOptions { asb, systems, .. } = &self.0.options;
        let (build, systems) = (asb.build.clone(), systems.clone());
        blocking(move || {
            for name in read_dir_sorted(&systems).unwrap_or_default() {
                if name != build {
                    // A folder that stays is only lost space, and the next update tries it again.
                    let _ = remove_all(join(&[&systems, &name]));
                }
            }
        })
        .await;
    }
}

/// `<platform>-<arch>[-musl]`
fn is_system_name(system: &str) -> bool {
    let is_part =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let name = system.strip_suffix("-musl").unwrap_or(system);
    name.split_once('-').is_some_and(|(platform, arch)| is_part(platform) && is_part(arch))
}

/// The version of a package, as JavaScript compares it: `exec` takes the text of any value, and `>` its number.
fn version_of(value: &Lossless, build: &str) -> AsbVersion {
    let field = |name| value.get(name).map(Lossless::to_value);
    let version = field("version").filter(js::truthy);
    let version = version.and_then(|version| js::try_string_of(&version).ok().map(|text| text.into_owned()));
    let built_at_ms = field("builtAtMs").map_or(f64::NAN, |time| js::number_of(&time));
    let build_at_ms = if built_at_ms.is_nan() { i64::MIN } else { built_at_ms.ceil() as i64 };
    AsbVersion { version: version.unwrap_or_default(), build: build.to_owned(), build_at_ms }
}

/// `{ api, version, build, builtAtMs, files: [{ path, data }] }`
fn package_text(asb: &AsbVersion, root: &str, files: &[&str], system: &str, archive: &str) -> io::Result<String> {
    let AsbVersion { version, build, build_at_ms } = asb;
    let version = js::stringify(&json!(version));
    let mut body = format!(r#"{{"api":1,"version":{version},"build":"{build}","builtAtMs":{build_at_ms},"files":["#);
    let mut add = |path: &str, file: &str| {
        body.push_str(if body.ends_with('[') { r#"{"path":""# } else { r#",{"path":""# });
        body.push_str(path);
        body.push_str(r#"","data":""#);
        BASE64_STANDARD.encode_string(read_file(file)?, &mut body);
        body.push_str(r#""}"#);
        io::Result::Ok(())
    };
    let is_program = |file: &&&str| file.strip_prefix(PROGRAMS_FOLDER).is_some_and(|rest| rest.starts_with('/'));
    for file in files.iter().filter(|file| !is_program(file)) {
        add(file, &join(&[root, file]))?;
    }
    add(PROGRAM_HASHES, &join(&[root, PROGRAM_HASHES]))?;
    add(&program_archive(system), archive)?;
    body.push_str("]}");
    Ok(body)
}

impl GroupUpdater for MachineUpdate {
    fn refusal(&self) -> String {
        self.0.kind.err().unwrap_or_default().to_owned()
    }

    fn state(&self) -> LocalFuture<UpdateStatus> {
        let update = self.clone();
        Box::pin(async move {
            if update.0.is_downloading.get() { UpdateStatus::running() } else { update.saved_state().await }
        })
    }

    fn start(&self, fetch_package: FetchPackage) -> LocalFuture<Result<(), GroupError>> {
        let update = self.clone();
        run_to_end(async move { update.install(fetch_package).await })
    }

    /// The automatic update tries each build one time, also after a restart. It is the only caller, so a damaged history gives its log line here, and
    /// `true`: no update, as after the error of 1.26.0.
    fn tried(&self, build: &str) -> LocalFuture<bool> {
        let (update, build) = (self.clone(), build.to_owned());
        Box::pin(async move {
            let history = update.read_history().await;
            if let Some(Lossless::String(tried)) = history.get("tried") {
                return tried.to_string_lossy().contains(&build);
            }
            let Some(tried) = tried_builds(&history) else {
                let reason = "((intermediate value).tried || []).includes is not a function";
                (update.0.options.log)(&format!("ASB cannot update itself: {reason}"));
                return true;
            };
            tried.contains(&text(&build))
        })
    }

    fn mark_tried(&self, build: &str) -> LocalFuture<Result<(), HttpError>> {
        let (update, build) = (self.clone(), text(build));
        run_to_end(async move {
            let history = update.read_history().await;
            let tried = tried_builds(&history);
            let mut tried = tried.ok_or_else(|| HttpError::new(500, "(history.tried || []) is not iterable"))?;
            tried.push(build);
            tried.drain(..tried.len().saturating_sub(TRIED_BUILDS));
            update.write_history(with(history, "tried", Lossless::Array(tried))).await
        })
    }

    fn package(&self, query: Vec<(String, String)>) -> LocalFuture<Result<TextReply, HttpError>> {
        let system = query.into_iter().find(|(name, _)| name == "system").map(|(_, system)| system);
        let update = self.clone();
        run_to_end(async move { update.send_package(system).await })
    }
}
