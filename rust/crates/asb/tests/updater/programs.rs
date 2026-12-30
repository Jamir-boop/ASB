//! Whole updates in a temporary home, with the test build of the engine.

use std::io;
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use asb::updater::WENT_BACK;
use asb_core::folder::read_dir_entries;
use asb_core::machine_update::sha256_hex;
use asb_core::package_files::{RUNTIME_FILES, executable};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;

/// No program of the PC gets a call that changes something: `scripts/asb` puts `/usr/bin` at the end of the PATH.
const FAKES: [&str; 14] = [
    "systemctl",
    "gsettings",
    "gnome-extensions",
    "gnome-shell",
    "claude",
    "codex",
    "opencode",
    "mcode",
    "kitty",
    "pkexec",
    "tailscale",
    "gtk-update-icon-cache",
    "update-desktop-database",
    "xdg-open",
];

struct Machine {
    home: TempDir,
    node: String,
    port: u16,
    root: String,
    launcher: String,
    from: String,
}

fn good(output: Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
    stdout
}

impl Machine {
    /// An installed 2.0.0 with an engine that runs. `kind` is `user` or `npm`.
    fn new(kind: &str) -> Self {
        let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let node = good(Command::new("node").args(["-p", "process.execPath"]).output().unwrap()).trim().to_owned();
        let bin = Path::new(&node).parent().unwrap();
        let npm = ["node_modules", "../lib/node_modules"].map(|name| bin.join(name).join("npm/bin/npm-cli.js"));
        let npm = npm.iter().find(|file| file.is_file()).map(text).expect("npm of this Node.js");
        let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let mut machine = Self { home, node, port, root: String::new(), launcher: String::new(), from: String::new() };
        for name in FAKES {
            write_program(machine.path(&format!("programs/{name}")), "#!/bin/sh\nexit 1\n");
        }
        for (name, target) in [("node", &machine.node), ("npm", &npm)] {
            std::os::unix::fs::symlink(target, machine.path(&format!("programs/{name}"))).unwrap();
        }
        fs::create_dir_all(machine.path("run")).unwrap();
        fs::set_permissions(machine.path("run"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir_all(machine.path("home")).unwrap();

        machine.from = NEW.into();
        let package = machine.save_package(NEW, "2.0.0");
        let old = machine.path("old");
        fs::rename(package, &old).unwrap();
        if kind == "user" {
            fs::rename(machine.path("new-programs"), format!("{old}/bin")).unwrap();
            good(machine.command(&format!("{old}/scripts/asb")).args(["--package", "install"]).output().unwrap());
            machine.root = machine.path("data/asb/releases/2.0.0");
            machine.launcher = machine.path("home/.local/bin/asb");
        } else {
            let archive = good(machine.node(&[&npm, "pack", &old, "--pack-destination", &machine.path("")]));
            let archive = machine.path(archive.trim().lines().last().unwrap());
            let prefix = machine.path("npm");
            good(machine.node(&[
                &npm,
                "install",
                "-g",
                "--offline",
                "--no-audit",
                "--no-fund",
                "--prefix",
                &prefix,
                &archive,
            ]));
            machine.root = machine.path("npm/lib/node_modules/agent-switch-board");
        }
        good(machine.asb(&["engine", "start"]));
        assert_eq!(machine.build().unwrap(), machine.from);
        machine
    }

    fn path(&self, name: &str) -> String {
        text(self.home.path().join(name))
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command.env_clear().current_dir(self.path("home")).env("HOME", self.path("home"));
        for (name, folder) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_RUNTIME_DIR", "run"),
            ("npm_config_cache", "npm-cache"),
        ] {
            command.env(name, self.path(folder));
        }
        command.env("PATH", format!("{}:/usr/bin:/bin", self.path("programs")));
        command.env("PORT", self.port.to_string()).env("ASB_TRAY", "0").stdin(Stdio::null());
        command
    }

    fn node(&self, args: &[&str]) -> Output {
        self.command(&self.node).args(args).output().unwrap()
    }

    fn asb(&self, args: &[&str]) -> Output {
        if self.launcher.is_empty() {
            return self.node(&[&[&*format!("{}/scripts/asb.mjs", self.root)], args].concat());
        }
        self.command(&self.launcher).args(args).output().unwrap()
    }

    fn service(&self) -> io::Result<Value> {
        Ok(serde_json::from_slice(&fs::read(self.path("run/asb/service.json"))?)?)
    }

    /// The build of the engine that answers.
    fn build(&self) -> Option<String> {
        let service = self.service().ok()?;
        let script = "const [port, token] = process.argv.slice(1);
            const reply = await fetch(`http://127.0.0.1:${port}/api/group`, { headers: { 'X-ASB-Source-Token': token } });
            process.stdout.write((await reply.json()).self.asbBuild);";
        let (port, token) = (service["port"].to_string(), service["sourceToken"].as_str()?.to_owned());
        let output = self.node(&["--input-type=module", "-e", script, &port, &token]);
        output.status.success().then(|| String::from_utf8(output.stdout).unwrap())
    }

    /// Saves the new package as an engine does, with the real program. `stamp` is the build that its engine tells.
    fn save_package(&self, stamp: &str, version: &str) -> String {
        let package = self.path(&format!("state/asb/update/{NEW}/package"));
        for file in RUNTIME_FILES {
            let bytes = fs::read(Path::new(REPOSITORY).join(file)).unwrap();
            if executable(file) {
                write_program(format!("{package}/{file}"), bytes);
            } else {
                write(format!("{package}/{file}"), bytes);
            }
        }
        let info = fs::read_to_string(format!("{package}/package.json")).unwrap();
        let mut info: Value = serde_json::from_str(&info).unwrap();
        info["version"] = json!(version);
        write(format!("{package}/package.json"), info.to_string());
        write(format!("{package}/src/build.txt"), format!("{stamp} 1900000000\n"));

        let programs = self.path("new-programs");
        fs::create_dir_all(&programs).unwrap();
        good(
            Command::new("strip").args(["-o", &format!("{programs}/asb"), env!("CARGO_BIN_EXE_asb")]).output().unwrap(),
        );
        for name in ["asb-board", "asb-musl", "asb-tray"] {
            write_program(format!("{programs}/{name}"), "#!/bin/sh\nexit 1\n");
        }
        let archive = format!("{package}/programs/linux-x64.tar.gz");
        fs::create_dir_all(format!("{package}/programs")).unwrap();
        let args = ["--format=ustar", "--use-compress-program=gzip -1", "-cf", &archive, "-C", &programs];
        good(Command::new("tar").args(args).args(["asb", "asb-board", "asb-musl", "asb-tray"]).output().unwrap());
        let hashes = json!({ "linux-x64": sha256_hex(&fs::read(&archive).unwrap()) });
        write(format!("{package}/programs/sha256.json"), hashes.to_string());
        package
    }

    fn update_to(&self, stamp: &str, version: &str) -> (Option<i32>, Value, Value) {
        self.save_package(stamp, version);
        let directory = self.path("state/asb/update");
        let plan = json!({
            "kind": if self.launcher.is_empty() { "npm" } else { "user" }, "root": self.root, "launcher": self.launcher, "directory": directory,
            "build": NEW, "from": self.from, "pid": self.service().unwrap()["pid"],
        });
        // The engine unpacks the updater of the new package next to it.
        let program = format!("{directory}/{NEW}/program/1/asb");
        write_program(&program, fs::read(self.path("new-programs/asb")).unwrap());
        let output = self.command(&program).args(["asb-update", &plan.to_string()]).output().unwrap();
        println!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        let left: Vec<_> = read_dir_entries(&directory).unwrap().into_iter().map(|entry| entry.name).collect();
        // Only the engine writes `history.json`.
        assert!(left == ["state.json"] || left == ["history.json", "state.json"], "{left:?}");
        let state: Value = serde_json::from_slice(&fs::read(format!("{directory}/state.json")).unwrap()).unwrap();
        (output.status.code(), state["state"].clone(), state["error"].clone())
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if !self.root.is_empty() {
            let _ = self.asb(&["engine", "stop"]);
        }
    }
}

/// The build names the folder that the updater deletes.
#[test]
fn a_bad_argument_changes_nothing() {
    let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let directory = home.path().join("update");
    write(directory.join("keep.txt"), "keep\n");
    let plan = |build: &str, kind: &str| json!({ "kind": kind, "root": home.path(), "launcher": "", "directory": directory, "build": build, "from": OLD, "pid": 1 });
    let refused = [plan("..", "npm"), plan("", "npm"), plan(NEW, "other"), json!(null), json!({ "build": NEW })];
    for argument in refused.map(|plan| plan.to_string()).into_iter().chain(["{".into()]) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_asb"));
        command.args(["asb-update", &argument]).env_clear().env("HOME", home.path()).env("PATH", home.path());
        for name in ["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"] {
            command.env(name, home.path());
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{argument}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "Error: ASB cannot read this update.\n");
    }
    let names = |folder: &Path| read_dir_entries(text(folder)).unwrap().into_iter().map(|entry| entry.name);
    assert_eq!(names(home.path()).chain(names(&directory)).collect::<Vec<_>>(), ["update", "keep.txt"]);
}

/// The updater with this `package.json` in the new package of an npm install. All its programs are made up, and `node` only writes its arguments and fails.
struct NpmUpdate {
    home: TempDir,
    output: Output,
}

impl NpmUpdate {
    fn new(package_json: &str) -> Self {
        Self::with(package_json, |_| {})
    }

    /// `change` changes the home folder before the updater starts.
    fn with(package_json: &str, change: impl FnOnce(&Path)) -> Self {
        let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let path = |name: &str| text(home.path().join(name));
        write_program(path("bin/systemctl"), "#!/bin/sh\nexit 1\n");
        let node = path("bin/node");
        write_program(&node, format!("#!/bin/sh\ncase \"$*\" in *) echo \"$*\" >> '{node}.log'; exit 1 ;; esac\n"));
        write(path("bin/node_modules/npm/bin/npm-cli.js"), "");
        write(path("npm/lib/node_modules/agent-switch-board/README.md"), "old\n");
        write(path(&format!("update/{NEW}/package/package.json")), package_json);
        write_program(path(&format!("update/{NEW}/package/bin/asb")), "#!/bin/sh\nexit 1\n");
        let plan = json!({
            "kind": "npm", "root": path("npm/lib/node_modules/agent-switch-board"), "launcher": "", "directory": path("update"), "build": NEW, "from": OLD,
            "pid": 5_000_077,
        });
        let mut command = Command::new(env!("CARGO_BIN_EXE_asb"));
        command.args(["asb-update", &plan.to_string()]).env_clear().env("HOME", home.path()).env("PATH", path("bin"));
        for name in ["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"] {
            command.env(name, home.path());
        }
        change(home.path());
        let output = command.output().unwrap();
        Self { home, output }
    }

    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.home.path().join(name)).ok()
    }
}

#[test]
fn an_npm_install_updates_with_the_npm_next_to_the_node_on_the_path() {
    let update = NpmUpdate::new("{\"version\":\"2.0.0\"}");
    let path = |name: &str| text(update.home.path().join(name));
    let calls = update.read("bin/node.log").expect("a call of npm");
    let (npm, folder) = (path("bin/node_modules/npm/bin/npm-cli.js"), path(&format!("update/{NEW}")));
    let pack = format!("{npm} pack {folder}/package --pack-destination {folder}/new");
    let start = format!("{} engine start", path("npm/lib/node_modules/agent-switch-board/scripts/asb.mjs"));
    assert_eq!(calls.lines().collect::<Vec<_>>(), [pack, start]);
    let state: Value = serde_json::from_str(&update.read("update/state.json").unwrap()).unwrap();
    assert_eq!((&state["state"], &state["error"]), (&json!("failed"), &json!("The installation failed.")));
}

/// SYN-358 and SWB-513: only the error is in the log, and the engine finds no result.
#[test]
fn a_damaged_package_json_ends_the_updater_before_its_first_step() {
    for (package_json, error) in [
        ("{\"version\":", "/package/package.json: "),
        ("", "/package/package.json: "),
        ("null", "Error: ASB package version must use MAJOR.MINOR.PATCH.\n"),
    ] {
        let update = NpmUpdate::new(package_json);
        let output = &update.output;
        assert_eq!((output.status.code(), &output.stdout[..]), (Some(1), &b""[..]), "{package_json}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.starts_with("Error: ") && stderr.contains(error), "{stderr}");
        assert_eq!((update.read("bin/node.log"), update.read("update/state.json")), (None, None));
        let names = read_dir_entries(text(update.home.path().join(format!("update/{NEW}")))).unwrap();
        assert_eq!(names.into_iter().map(|entry| entry.name).collect::<Vec<_>>(), ["package"]);
    }
}

/// SYN-322: the log has the name of the error that ends the updater.
#[test]
#[cfg(target_os = "linux")]
fn an_error_that_ends_the_updater_has_its_name() {
    if rustix::process::geteuid().is_root() {
        // Root can write to each folder.
        return;
    }
    let package = format!("update/{NEW}/package");
    let new = format!("update/{NEW}");
    for (folder, call, file, is_saved) in
        [("update", "open", "update/state.json.tmp", false), (&*package, "rm", &*new, true)]
    {
        let set_mode =
            |home: &Path, mode| fs::set_permissions(home.join(folder), fs::Permissions::from_mode(mode)).unwrap();
        let update = NpmUpdate::with("{\"version\":\"2.0.0\"}", |home| set_mode(home, 0o555));
        set_mode(update.home.path(), 0o755);
        let file = text(update.home.path().join(file));
        let wanted = format!("Error: EACCES: permission denied, {call} '{file}'\n");
        assert_eq!(
            (update.output.status.code(), String::from_utf8_lossy(&update.output.stderr)),
            (Some(1), wanted.into())
        );
        assert_eq!(update.read("update/state.json").is_some(), is_saved);
    }
}

/// The board that the updater opens lives on without it.
#[test]
fn the_board_opens_detached_with_no_stdio() {
    let mut board = None;
    let update = NpmUpdate::with("{\"version\":\"2.0.0\"}", |home| {
        let script = text(home.join("npm/lib/node_modules/agent-switch-board/bin/asb-board"));
        write(&script, "read -r line\n");
        let start = Command::new("/bin/sh").args([&*script, "-"]).stdin(Stdio::piped()).spawn().unwrap();
        // npm fails after the end of the open board, so the updater opens it again.
        let (id, opened) = (start.id(), text(home.join("opened")));
        let pack = format!(
            r#"*" pack "*) kill {id}; while read -r stat < /proc/{id}/stat; do case "$stat" in *") Z "*) break ;; esac; done; exit 1 ;;"#
        );
        let open = format!(
            r#"*/scripts/asb.mjs) read -r id name state parent group session rest < /proc/$$/stat; seen="$((session == id))"
            for file in 0 1 2; do if [ /proc/$$/fd/$file -ef /dev/null ]; then seen="$seen $file"; fi; done; echo "$seen" > '{opened}' ;;"#
        );
        let node = home.join("bin/node");
        let own = fs::read_to_string(&node).unwrap();
        write_program(&node, own.replace("case \"$*\" in ", &format!("case \"$*\" in {pack} {open} ")));
        board = Some(start);
    });
    board.unwrap().wait().unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let opened = loop {
        match update.read("opened").filter(|text| text.ends_with('\n')) {
            Some(opened) => break opened,
            None => assert!(Instant::now() < end, "No board opened: {:?}", update.output),
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // It has its own session, and its three files are `/dev/null`.
    assert_eq!(opened, "1 0 1 2\n");
}

/// The way back installs the copy of the old release. It takes three minutes, which are the waits for the new engine.
#[test]
#[ignore = "needs Node.js with npm and runs a temporary engine"]
fn a_real_2_0_comes_back_from_the_same_version_and_from_a_higher_version() {
    for (kind, versions) in [("user", &["2.0.0", "2.0.1"][..]), ("npm", &["2.0.1"])] {
        let machine = Machine::new(kind);
        let files = || {
            let read = |file: &str| fs::read(format!("{}/{file}", machine.root)).unwrap();
            let files = RUNTIME_FILES.into_iter().chain(["bin/asb", "bridge/bin/asb", "programs/linux-x64.tar.gz"]);
            files.map(|file| sha256_hex(&read(file))).collect::<Vec<_>>()
        };
        let launcher = || fs::read(&machine.launcher).ok();
        let before = (files(), launcher());
        for version in versions {
            let (code, state, error) = machine.update_to(OLD, version);
            assert_eq!((code, state.as_str().unwrap(), error.as_str().unwrap()), (Some(1), "failed", WENT_BACK));
            assert_eq!(machine.build().as_deref(), Some(NEW));
            assert_eq!((files(), launcher()), before, "{kind} {version}");
        }
        let (code, state, error) = machine.update_to(NEW, "2.0.1");
        assert_eq!((code, state.as_str().unwrap(), error.as_str().unwrap()), (Some(0), "done", ""), "{kind}");
        assert_eq!(machine.build().as_deref(), Some(NEW));
    }
}
