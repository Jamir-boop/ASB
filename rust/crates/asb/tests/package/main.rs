//! `asb --package`: the tests of 1.26.0 for the per-user install, the release packages, and the top-bar extension.

#![cfg(target_os = "linux")]

mod build;
mod files;
mod install;
mod launcher;
mod live;
mod oracle;
mod panel;
mod program;
mod records;
mod signals;
mod way_back;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

use asb::package::{self, Installed, PackageOptions, Uninstalled};
use asb_core::folder::read_dir_entries;
use asb_core::machine_update::sha256_hex;
use asb_core::package_files::{RUNTIME_FILES, executable, installed_programs, program_names};
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOptions, RunOutput, run_command};
use serde_json::{Value, json};
use tempfile::TempDir;

const VERSION: &str = "2.0.0";
const SYSTEM: &str = "linux-x64";
const SYSTEMS: [&str; 5] = ["linux-x64", "linux-arm64", "linux-x64-musl", "linux-arm64-musl", "win32-x64"];
const APP_ID: &str = "local.asb.AgentSwitchBoard";

/// The root of the repository.
const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

/// The bytes of a made-up program.
fn program_text(system: &str, name: &str) -> String {
    format!("#!/bin/sh\necho '{system} {name}'\n")
}

/// The archives of made-up programs, and `sha256.json`: the files of the folder `programs`.
static PROGRAMS: LazyLock<Vec<(String, Vec<u8>)>> = LazyLock::new(|| {
    let temporary = tempfile::tempdir().unwrap();
    write_programs(temporary.path());
    pack_programs(temporary.path())
});

fn pack_programs(folder: &Path) -> Vec<(String, Vec<u8>)> {
    let mut hashes = BTreeMap::new();
    let mut files = Vec::new();
    for system in SYSTEMS {
        let args = [
            "--format=ustar",
            "--mode=0755",
            "--owner=0",
            "--group=0",
            "--numeric-owner",
            "--mtime=@0",
            "-czf",
            "-",
            "-C",
        ];
        let mut tar = Command::new("tar");
        tar.args(args).arg(folder.join(system)).args(program_names(system));
        let output = tar.output().unwrap();
        assert!(output.status.success());
        hashes.insert(system, sha256_hex(&output.stdout));
        files.push((format!("{system}.tar.gz"), output.stdout));
    }
    files.push(("sha256.json".into(), serde_json::to_vec(&hashes).unwrap()));
    files
}

/// `<folder>/<system>/<program>`
fn write_programs(folder: &Path) {
    for system in SYSTEMS {
        for name in program_names(system) {
            write(folder.join(system).join(name), program_text(system, name));
        }
    }
}

fn write(file: impl AsRef<Path>, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(file.as_ref().parent().unwrap()).unwrap();
    fs::write(file, bytes).unwrap();
}

fn write_program(file: impl AsRef<Path>, text: &str) {
    write(&file, text);
    chmod(file, 0o755);
}

fn chmod(file: impl AsRef<Path>, mode: u32) {
    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(file: impl AsRef<Path>) -> u32 {
    fs::symlink_metadata(file).unwrap().permissions().mode() & 0o7777
}

fn is_there(file: impl AsRef<Path>) -> bool {
    fs::symlink_metadata(file).is_ok()
}

fn text(path: impl AsRef<Path>) -> String {
    path.as_ref().to_str().unwrap().to_owned()
}

/// The names in a folder, sorted by byte.
fn names(folder: impl AsRef<Path>) -> Vec<String> {
    read_dir_entries(text(folder)).unwrap().into_iter().map(|entry| entry.name).collect()
}

/// Each file and link below a folder: its path, and its mode with its bytes or its target.
fn tree(root: impl AsRef<Path>) -> BTreeMap<String, String> {
    fn add(root: &Path, folder: &Path, tree: &mut BTreeMap<String, String>) {
        for name in names(folder) {
            let path = folder.join(name);
            let info = fs::symlink_metadata(&path).unwrap();
            if info.is_dir() {
                add(root, &path, tree);
                continue;
            }
            let value = if info.is_symlink() {
                format!("-> {}", fs::read_link(&path).unwrap().display())
            } else {
                format!("{:o} {}", mode(&path), sha256_hex(&fs::read(&path).unwrap()))
            };
            tree.insert(text(path.strip_prefix(root).unwrap()), value);
        }
    }
    let mut result = BTreeMap::new();
    if root.as_ref().is_dir() {
        add(root.as_ref(), root.as_ref(), &mut result);
    }
    result
}

/// A small package: each file has its own name as its text, except the ones that ASB reads.
fn write_source(source: &Path, version: &str) {
    for file in RUNTIME_FILES {
        write(source.join(file), format!("{file} of {version}\n"));
    }
    write(source.join("package.json"), json!({ "name": "asb", "version": version }).to_string());
    for (name, bytes) in PROGRAMS.iter() {
        write(source.join("programs").join(name), bytes);
    }
}

/// The files of the repository with made-up programs.
fn write_real_source(source: &Path) -> String {
    write_source(source, "0.0.0");
    for file in RUNTIME_FILES {
        fs::copy(Path::new(REPOSITORY).join(file), source.join(file)).unwrap();
    }
    let package: Value = serde_json::from_slice(&fs::read(source.join("package.json")).unwrap()).unwrap();
    package["version"].as_str().unwrap().to_owned()
}

fn output(stdout: impl Into<String>) -> Result<RunOutput, RunError> {
    Ok(RunOutput { stdout: stdout.into(), stderr: String::new() })
}

/// A made-up home with a package. No program of the PC runs, except where a test gives another runner.
struct Home {
    temporary: TempDir,
    env: Env,
    source: String,
    /// What `gnome-shell --version` prints; empty when it is not installed.
    gnome_shell: &'static str,
    /// Why the board cannot run.
    board: &'static str,
    system: &'static str,
    lines: RefCell<Vec<String>>,
    warnings: RefCell<Vec<String>>,
    /// The environment that the default features get.
    feature_env: RefCell<Option<Env>>,
}

impl Home {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        for name in ["openssl", "xdg-open", "node"] {
            write_program(root.join("programs").join(name), "#!/bin/sh\nexit 0\n");
        }
        write_source(&root.join("source"), VERSION);
        let env = [
            ("PATH", root.join("programs")),
            ("XDG_DATA_HOME", root.join("data")),
            ("ASB_NODE", root.join("programs/node")),
        ];
        Self {
            env: env.map(|(name, value)| (name.to_owned(), text(value))).into(),
            source: text(root.join("source")),
            temporary,
            gnome_shell: "",
            board: "GTK 4 is not installed.",
            system: SYSTEM,
            lines: RefCell::default(),
            warnings: RefCell::default(),
            feature_env: RefCell::default(),
        }
    }

    fn with_board() -> Self {
        Self { board: "", ..Self::new() }
    }

    fn with_panel() -> Self {
        Self { gnome_shell: "GNOME Shell 48.7\n", ..Self::new() }
    }

    fn path(&self, name: &str) -> String {
        text(self.temporary.path().join(name))
    }

    fn data(&self, name: &str) -> String {
        self.path(&format!("data/{name}"))
    }

    fn launcher(&self) -> String {
        self.path("home/.local/bin/asb")
    }

    fn icon(&self) -> String {
        self.data(&format!("icons/hicolor/scalable/apps/{APP_ID}.svg"))
    }

    fn desktop(&self) -> String {
        self.data(&format!("applications/{APP_ID}.desktop"))
    }

    fn panel(&self, name: &str) -> String {
        self.data(&format!("gnome-shell/extensions/asb@jamir-boop.github.io/{name}"))
    }

    fn record_file(&self) -> String {
        self.data("asb/install.json")
    }

    fn release(&self) -> String {
        self.data("asb/releases/2.0.0")
    }

    fn record(&self) -> Value {
        serde_json::from_slice(&fs::read(self.record_file()).unwrap()).unwrap()
    }

    /// The keys of `files` in the record, in their order.
    fn managed(&self) -> Vec<String> {
        self.record()["files"].as_object().unwrap().keys().cloned().collect()
    }

    fn with<T>(&self, call: impl FnOnce(PackageOptions) -> T) -> T {
        let gnome_shell = self.gnome_shell;
        let root = fs::canonicalize(self.temporary.path()).unwrap();
        // No Node.js of the PC counts. A made-up one with `exit 1` in its text is too old.
        let made_up_node = |node: &str| {
            let node = fs::canonicalize(node).ok().filter(|node| node.starts_with(&root))?;
            (!fs::read_to_string(&node).unwrap().contains("exit 1")).then(|| text(node))
        };
        let run = move |program: &str, args: &[&str], options: &RunOptions| match (program, args) {
            ("gnome-shell", ["--version"]) if !gnome_shell.is_empty() => output(gnome_shell),
            ("/bin/sh", ["-c", "command -v node"]) => run_command(program, args, options),
            _ => Err(RunError { message: format!("spawnSync {program} ENOENT"), ..RunError::default() }),
        };
        let home = self.path("home");
        let board = || self.board.to_owned();
        let add_default_features = |env: &Env| {
            self.feature_env.replace(Some(env.clone()));
            Ok(())
        };
        call(PackageOptions {
            run: &run,
            check_node: &|node, _| made_up_node(node),
            log: &|line| self.lines.borrow_mut().push(line.to_owned()),
            warn: &|line| self.warnings.borrow_mut().push(line.to_owned()),
            platform: Platform::Linux,
            ..PackageOptions::new(&self.source, &self.env, Ok(&home), self.system, &board, &add_default_features)
        })
    }

    fn try_install(&self) -> io::Result<Installed> {
        self.with(|options| package::install(&options))
    }

    fn install(&self) -> Installed {
        self.try_install().unwrap()
    }

    fn install_error(&self) -> String {
        self.try_install().unwrap_err().to_string()
    }

    fn try_uninstall(&self) -> io::Result<Uninstalled> {
        self.with(|options| package::uninstall(&options))
    }

    fn uninstall(&self) -> Uninstalled {
        self.try_uninstall().unwrap()
    }

    /// The exit code of a command, with its lines and its warnings.
    fn main(&self, args: &[&str]) -> (i32, Vec<String>, Vec<String>) {
        self.lines.take();
        self.warnings.take();
        let code = self.with(|options| package::main(args, &options));
        (code, self.lines.take(), self.warnings.take())
    }
}

/// The files of an installed release, sorted.
fn release_files(system: &str) -> Vec<String> {
    let programs = PROGRAMS.iter().map(|(name, _)| format!("programs/{name}"));
    let files = RUNTIME_FILES.iter().map(|file| (*file).to_owned());
    let mut files: Vec<_> = files.chain(programs).chain(installed_programs(system)).collect();
    files.sort();
    files
}
