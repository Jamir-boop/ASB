//! Whole updates of a real 1.26.0 with a real engine, from the script of the new package to the end, in a temporary home. Start them with `--ignored`.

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
    npm: String,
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
    /// An installed 1.26.0 with an engine that runs. `kind` is `user` or `npm`.
    fn new(kind: &str) -> Self {
        let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let node = good(Command::new("node").args(["-p", "process.execPath"]).output().unwrap()).trim().to_owned();
        let bin = Path::new(&node).parent().unwrap();
        let npm = ["node_modules", "../lib/node_modules"].map(|name| bin.join(name).join("npm/bin/npm-cli.js"));
        let npm = npm.iter().find(|file| file.is_file()).map(text).expect("npm of this Node.js");
        let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let mut machine =
            Self { home, node, npm, port, root: String::new(), launcher: String::new(), from: String::new() };
        for name in FAKES {
            write_program(machine.path(&format!("programs/{name}")), "#!/bin/sh\nexit 1\n");
        }
        fs::create_dir_all(machine.path("run")).unwrap();
        fs::set_permissions(machine.path("run"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir_all(machine.path("home")).unwrap();

        let baseline = std::env::var("ASB_BASELINE").expect("ASB_BASELINE is the folder of 1.26.0.");
        let old = machine.path("old");
        fs::create_dir(&old).unwrap();
        // A Git archive has the stamp of its build.
        let archive = machine.path("old.tar");
        good(Command::new("git").args(["-C", &baseline, "archive", "-o", &archive, "HEAD"]).output().unwrap());
        good(Command::new("tar").args(["-xf", &archive, "-C", &old]).output().unwrap());
        machine.from = fs::read_to_string(format!("{old}/src/build.txt")).unwrap()[..40].to_owned();
        if kind == "user" {
            good(machine.node(&[&format!("{old}/scripts/asb-package.mjs"), "install"]));
            machine.root = machine.path("data/asb/releases/1.26.0");
            machine.launcher = machine.path("home/.local/bin/asb");
        } else {
            let npm = machine.npm.clone();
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
        command.env("PATH", format!("{}:/usr/bin:/bin", self.path("programs"))).env("ASB_NODE", &self.node);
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

    /// Saves the new package as an engine of 1.x does, with the real program. `stamp` is the build that its engine tells.
    fn save_package(&self, stamp: &str, version: &str) -> String {
        let package = self.path(&format!("state/asb/update/{NEW}/package"));
        for file in RUNTIME_FILES {
            let bytes = fs::read(Path::new(REPOSITORY).join(file)).unwrap();
            // An engine of 1.x gives only these files the execute bits.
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

    /// Runs the updater to its end. The result is its exit code, and the state with its error.
    fn update(&self, stamp: &str) -> (Option<i32>, Value, Value) {
        self.update_to(stamp, "2.0.0")
    }

    fn update_to(&self, stamp: &str, version: &str) -> (Option<i32>, Value, Value) {
        let package = self.save_package(stamp, version);
        let directory = self.path("state/asb/update");
        let plan = json!({
            "kind": if self.launcher.is_empty() { "npm" } else { "user" }, "root": self.root, "launcher": self.launcher, "directory": directory,
            "build": NEW, "from": self.from, "pid": self.service().unwrap()["pid"],
        });
        let mut updater = self.command(&self.node);
        // An engine keeps the `ASB_NODE` of its start, also when this Node.js is gone.
        updater.args([&format!("{package}/scripts/asb-update.mjs"), &plan.to_string()]).env("ASB_NODE", "/gone/node");
        let output = updater.output().unwrap();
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

/// 1.26.0 checks nothing here. The build names the folder that the updater deletes, so 2.0.0 does.
#[test]
fn a_bad_argument_changes_nothing() {
    let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let directory = home.path().join("update");
    write(directory.join("keep.txt"), "keep\n");
    let plan = |build: &str, kind: &str| json!({ "kind": kind, "root": home.path(), "launcher": "", "directory": directory, "build": build, "from": OLD, "pid": 1 });
    let refused = [plan("..", "npm"), plan("", "npm"), plan(NEW, "other"), json!(null), json!({ "build": NEW })];
    let refused = refused.map(|plan| (plan.to_string(), "Error: ASB cannot read this update.\n"));
    for (argument, error) in refused.into_iter().chain([("{".into(), "SyntaxError")]) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_asb"));
        command.args(["asb-update", &argument]).env_clear().env("HOME", home.path()).env("PATH", home.path());
        for name in ["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"] {
            command.env(name, home.path());
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{argument}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(error), "{output:?}");
    }
    let names = |folder: &Path| read_dir_entries(text(folder)).unwrap().into_iter().map(|entry| entry.name);
    assert_eq!(names(home.path()).chain(names(&directory)).collect::<Vec<_>>(), ["update", "keep.txt"]);
}

/// The updater of an engine of 2.x with this `package.json` in the new package of an npm install. All its programs are made up, and `node` stands for a
/// Node.js 20 with no SQLite.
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
        let check = format!(
            "*sqlite*) exit 1 ;; *execPath*) printf '\\0%s\\0' '{node}' ;; *) echo \"$*\" >> '{node}.log'; exit 1 ;;"
        );
        write_program(&node, format!("#!/bin/sh\ncase \"$*\" in {check} esac\n"));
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

/// 1.26.0 has no check here, because its updater runs npm with its own Node.js. 2.x needs no SQLite.
#[test]
#[cfg(target_os = "linux")]
fn an_npm_install_updates_with_a_node_that_has_no_sqlite() {
    let update = NpmUpdate::new("{\"version\":\"2.0.0\"}");
    let path = |name: &str| text(update.home.path().join(name));
    let calls = update.read("bin/node.log").expect("a call of npm");
    let (npm, folder) = (path("bin/node_modules/npm/bin/npm-cli.js"), path(&format!("update/{NEW}")));
    let pack = format!("{npm} pack {folder}/package/ --pack-destination {folder}/new");
    let start = format!("{} engine start", path("npm/lib/node_modules/agent-switch-board/scripts/asb.mjs"));
    assert_eq!(calls.lines().collect::<Vec<_>>(), [pack, start]);
    let state: Value = serde_json::from_str(&update.read("update/state.json").unwrap()).unwrap();
    assert_eq!((&state["state"], &state["error"]), (&json!("failed"), &json!("The installation failed.")));
}

/// SYN-358 and SWB-513: only the error is in the log, and the engine finds no result.
#[test]
fn a_damaged_package_json_ends_the_updater_before_its_first_step() {
    for (package_json, error) in [
        ("{\"version\": }", "SyntaxError: Unexpected token '}', \"{\"version\": }\" is not valid JSON\n"),
        ("{\"version\":", "SyntaxError: Unexpected end of JSON input\n"),
        ("", "SyntaxError: Unexpected end of JSON input\n"),
        ("null", "TypeError: Cannot read properties of null (reading 'version')\n"),
    ] {
        let update = NpmUpdate::new(package_json);
        let output = &update.output;
        assert_eq!((output.status.code(), &output.stdout[..]), (Some(1), &b""[..]), "{package_json}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.ends_with(error), "{stderr}");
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
    for (folder, call, file, is_saved) in
        [("update", "open", "state.json.tmp", false), (&*package, "rmdir", "bin", true)]
    {
        let set_mode =
            |home: &Path, mode| fs::set_permissions(home.join(folder), fs::Permissions::from_mode(mode)).unwrap();
        let update = NpmUpdate::with("{\"version\":\"2.0.0\"}", |home| set_mode(home, 0o555));
        set_mode(update.home.path(), 0o755);
        let file = text(update.home.path().join(folder).join(file));
        let wanted = format!("Error: EACCES: permission denied, {call} '{file}'\n");
        assert_eq!(
            (update.output.status.code(), String::from_utf8_lossy(&update.output.stderr)),
            (Some(1), wanted.into())
        );
        assert_eq!(update.read("update/state.json").is_some(), is_saved);
    }
}

/// `test/machine-update.test.mjs:422`: the board that the updater opens lives on without it.
#[test]
#[cfg(target_os = "linux")]
fn the_board_opens_detached_with_no_stdio() {
    let mut board = None;
    let update = NpmUpdate::with("{\"version\":\"2.0.0\"}", |home| {
        let script = text(home.join("npm/lib/node_modules/agent-switch-board/scripts/asb-board.py"));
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

const DONE: (Option<i32>, &str, &str) = (Some(0), "done", "");

#[test]
#[ignore = "needs Node.js and the folder of 1.26.0 in ASB_BASELINE"]
fn a_real_1_26_of_a_user_updates_to_2_0() {
    let machine = Machine::new("user");
    let (code, state, error) = machine.update(NEW);
    assert_eq!((code, state.as_str().unwrap(), error.as_str().unwrap()), DONE);
    assert_eq!(machine.build().as_deref(), Some(NEW));
    assert!(fs::read_to_string(&machine.launcher).unwrap().contains("/releases/2.0.0/scripts/asb'"));
    let status = good(machine.asb(&["engine", "status"]));
    assert!(status.starts_with("ASB engine: running."), "{status}");
}

/// It takes one minute, which is the wait for the new engine.
#[test]
#[ignore = "needs Node.js and the folder of 1.26.0 in ASB_BASELINE"]
fn a_real_1_26_of_a_user_comes_back_when_the_new_engine_has_another_build() {
    let machine = Machine::new("user");
    let launcher = fs::read(&machine.launcher).unwrap();
    let (code, state, error) = machine.update(OLD);
    assert_eq!((code, state.as_str().unwrap(), error.as_str().unwrap()), (Some(1), "failed", WENT_BACK));
    assert_eq!(machine.build(), Some(machine.from.clone()));
    assert_eq!(fs::read(&machine.launcher).unwrap(), launcher);
}

#[test]
#[ignore = "needs Node.js and the folder of 1.26.0 in ASB_BASELINE"]
fn a_real_1_26_of_npm_updates_to_2_0_also_with_no_install_scripts() {
    for has_scripts in [true, false] {
        let machine = Machine::new("npm");
        if !has_scripts {
            write(machine.path("home/.npmrc"), "ignore-scripts=true\n");
        }
        // The npm step of the new package adds the hook for this app.
        fs::create_dir(machine.path("home/.gemini")).unwrap();
        let (code, state, error) = machine.update(NEW);
        assert_eq!((code, state.as_str().unwrap(), error.as_str().unwrap()), DONE);
        assert_eq!(machine.build().as_deref(), Some(NEW));
        for program in ["bin/asb", "bin/asb-board", "bin/asb-tray", "bridge/bin/asb"] {
            let info = fs::metadata(format!("{}/{program}", machine.root)).unwrap();
            assert_eq!(info.permissions().mode() & 0o777, 0o755, "{program}");
        }
        assert!(Path::new(&machine.root).join("programs/linux-x64.tar.gz").is_file());
        // The link of npm starts it too.
        let status = machine.command(&machine.path("npm/bin/asb")).args(["engine", "status"]).output().unwrap();
        assert!(good(status).starts_with("ASB engine: running."));
        let hooks = fs::read_to_string(machine.path("home/.gemini/config/hooks.json")).unwrap_or_default();
        assert_eq!(hooks.contains(&format!("'{}/scripts/asb' agent agy-hook", machine.root)), has_scripts, "{hooks}");
    }
}

/// It takes one minute, which is the wait for the new engine.
#[test]
#[ignore = "needs Node.js and the folder of 1.26.0 in ASB_BASELINE"]
fn a_real_1_26_of_npm_comes_back_when_the_new_engine_has_another_build() {
    let machine = Machine::new("npm");
    let (code, state, error) = machine.update(OLD);
    assert_eq!((code, state.as_str().unwrap(), error.as_str().unwrap()), (Some(1), "failed", WENT_BACK));
    assert_eq!(machine.build(), Some(machine.from.clone()));
    assert!(!Path::new(&machine.root).join("bin").exists());
}

/// The way back of 2.x installs the copy of the old release. It takes three minutes, which are the waits for the new engine.
#[test]
#[ignore = "needs Node.js and the folder of 1.26.0 in ASB_BASELINE"]
fn a_real_2_0_comes_back_from_the_same_version_and_from_a_higher_version() {
    for (kind, versions) in [("user", &["2.0.0", "2.0.1"][..]), ("npm", &["2.0.1"])] {
        let mut machine = Machine::new(kind);
        assert_eq!(machine.update(NEW).0, Some(0));
        machine.from = NEW.into();
        if kind == "user" {
            machine.root = machine.path("data/asb/releases/2.0.0");
        }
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
    }
}
