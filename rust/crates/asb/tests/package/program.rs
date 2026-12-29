//! The commands in the real program `<package>/bin/asb`, which part 3E2 and `asb --package` start.

use std::os::unix::fs::symlink;
use std::process::Output;

use super::*;

/// A package with the real program, next to the build because a hard link stays on one file system.
struct Package {
    temporary: TempDir,
}

impl Package {
    fn new() -> Self {
        let package = Self { temporary: tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap() };
        write_source(Path::new(&package.path("source")), VERSION);
        fs::create_dir(package.path("source/bin")).unwrap();
        fs::hard_link(env!("CARGO_BIN_EXE_asb"), package.path("source/bin/asb")).unwrap();
        let probe = r#"{"gtk":[4,18,6],"adw":[1,7,6],"glib":[2,84,4],"trayHost":null}"#;
        write_program(package.path("source/bin/asb-tray"), &format!("#!/bin/sh\necho '{probe}'\n"));
        for name in ["openssl", "xdg-open", "node"] {
            write_program(package.path(&format!("programs/{name}")), "#!/bin/sh\nexit 0\n");
        }
        write_program(package.path("programs/gnome-shell"), "#!/bin/sh\necho GNOME Shell 48.7\n");
        for name in ["tar", "gzip", "sleep"] {
            if let Some(program) =
                ["/usr/bin", "/bin"].map(|folder| format!("{folder}/{name}")).iter().find(|file| is_there(file))
            {
                symlink(program, package.path(&format!("programs/{name}"))).unwrap();
            }
        }
        package
    }

    fn path(&self, name: &str) -> String {
        text(self.temporary.path().join(name))
    }

    fn command(&self, args: &[&str], umask: &str) -> Output {
        self.command_with(&[], args, umask)
    }

    fn command_with(&self, env: &[(&str, &str)], args: &[&str], umask: &str) -> Output {
        self.start(&self.path("source/bin/asb"), env, args, umask)
    }

    fn start(&self, program: &str, env: &[(&str, &str)], args: &[&str], umask: &str) -> Output {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "umask $1; shift; exec \"$@\"", "sh", umask, program]).args(args);
        command.env_clear().env("HOME", self.path("home")).env("XDG_DATA_HOME", self.path("data"));
        // An install adds the default features, which can use this folder.
        command.env("XDG_RUNTIME_DIR", self.path("run"));
        command.env("PATH", self.path("programs")).envs(env.iter().copied()).current_dir(self.temporary.path());
        command.output().unwrap()
    }

    fn data(&self) -> BTreeMap<String, String> {
        tree(self.path("data"))
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn json_of(output: &Output) -> Value {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    let start = text.find(['{', '[']).unwrap();
    serde_json::Deserializer::from_str(&text[start..]).into_iter().next().unwrap().unwrap()
}

/// The modes do not depend on the umask of the caller.
#[test]
fn install_check_stage_and_uninstall_work_in_the_program_with_each_umask() {
    let mut first = None;
    for umask in ["022", "077", "002"] {
        let package = Package::new();
        let output = package.command(&["--package", "install"], umask);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let result = json_of(&output);
        assert_eq!(result["directory"], package.path("data/asb/releases/2.0.0"));
        assert_eq!(result["nodeExecutable"], package.path("programs/node"));
        assert_eq!(result["panel"], "added");
        let release = tree(package.path("data/asb/releases/2.0.0"));
        assert_eq!(release.keys().cloned().collect::<Vec<_>>(), release_files(SYSTEM));
        assert_eq!(mode(package.path("data/asb/releases/2.0.0")), 0o755);
        assert_eq!(mode(package.path("home/.local/bin/asb")), 0o755);
        assert_eq!(mode(package.path("data/asb/install.json")), 0o600);
        let panel = tree(package.path("data/gnome-shell"));
        assert!(panel.values().all(|value| value.starts_with("644 ")));
        assert_eq!(*first.get_or_insert((release.clone(), panel.clone())), (release.clone(), panel));

        let staged = package.path("new/nested");
        for folder in ["new/nested", &staged] {
            let output = package.command(&["asb-package", "stage", folder], umask);
            assert_eq!(json_of(&output), json!({ "directory": staged, "files": release.len() }));
            assert_eq!(tree(&staged), release);
        }
        let check = json_of(&package.command(&["--package", "check"], umask));
        let keys: Vec<_> = check.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["nodeExecutable", "pythonExecutable", "boardOk", "gnomeShell"]);
        assert_eq!(check["gnomeShell"], 48);
        let output = package.command(&["--package", "uninstall"], umask);
        assert_eq!(json_of(&output)["kept"], json!([]));
        assert_eq!(package.data(), BTreeMap::new());
    }
}

/// `asb-package.test.mjs:309`
#[test]
fn package_install_and_updates_add_the_agy_hook_and_bridge_honor_off_and_warn_on_failure() {
    let package = Package::new();
    for file in ["bridge/dist/agy.js", "bridge/.codex-plugin/plugin.json"] {
        fs::copy(Path::new(REPOSITORY).join(file), package.path(&format!("source/{file}"))).unwrap();
    }
    fs::create_dir(package.path("source/bridge/bin")).unwrap();
    fs::hard_link(package.path("source/bin/asb"), package.path("source/bridge/bin/asb")).unwrap();
    fs::create_dir_all(package.path("home/.gemini")).unwrap();
    let agy = package.path("programs/agy");
    write_program(&agy, "#!/bin/sh\nif [ \"$2\" = add ]; then echo \"$@\" >> \"$HOME/calls\"; fi\n");
    let install = || {
        let output =
            package.command_with(&[("XDG_CONFIG_HOME", &package.path("config"))], &["--package", "install"], "022");
        let (stdout, stderr) = (String::from_utf8(output.stdout.clone()).unwrap(), stderr(&output));
        assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
        let is_line = |line: &&str| line.starts_with("Turned on: ") || line.starts_with("Warning: ");
        stdout.lines().chain(stderr.lines()).filter(is_line).map(str::to_owned).collect::<Vec<_>>()
    };
    if rustix::process::geteuid().is_root() {
        return assert_eq!(install(), <[String; 0]>::default());
    }
    assert_eq!(
        install(),
        ["Turned on: Antigravity CLI sessions (agy found). To turn it off: asb features remove agy-sessions."]
    );
    let hooks = fs::read_to_string(package.path("home/.gemini/config/hooks.json")).unwrap();
    assert!(hooks.contains(&package.path("home/.local/bin/asb")), "{hooks}");
    let calls = fs::read_to_string(package.path("home/calls")).unwrap();
    assert!(calls.starts_with("mcp add asb-bridge "), "{calls}");

    let off = package.path("config/asb/features.json");
    write(&off, "{\"version\":1,\"off\":[\"agy-sessions\"]}");
    write_program(&agy, "#!/bin/sh\nexit 1\n");
    assert_eq!(install(), <[String; 0]>::default());
    fs::remove_file(off).unwrap();
    let lines = install();
    let failed = "Warning: Antigravity CLI sessions: agy mcp add failed";
    assert!(lines.last().is_some_and(|line| line.starts_with(failed)), "{lines:?}");
}

/// `asb-package.test.mjs:357`, with the reason of the real check.
#[test]
fn an_install_with_old_libraries_warns_and_goes_on_without_the_window() {
    let package = Package::new();
    let probe = r#"{"gtk":[4,8,3],"adw":[1,2,2],"glib":[2,74,6],"trayHost":null}"#;
    write_program(package.path("source/bin/asb-tray"), &format!("#!/bin/sh\necho '{probe}'\n"));
    let output = package.command(&["--package", "install"], "022");
    let warning = "ASB will run without its window: GTK 4.8 is older than 4.14. Libadwaita 1.2 is older than 1.5. Run asb doctor for details.\n";
    assert_eq!((output.status.code(), stderr(&output)), (Some(0), warning.into()));
    assert_eq!(json_of(&package.command(&["--package", "check"], "022"))["boardOk"], false);
}

/// The way back of an update of 2.x: the updater runs `scripts/asb --package install` of its copy of the old release.
#[test]
fn the_copy_of_a_release_installs_itself_again() {
    let package = Package::new();
    write_program(
        package.path("source/scripts/asb"),
        &fs::read_to_string(format!("{REPOSITORY}/scripts/asb")).unwrap(),
    );
    let install = |program: &str, version: &str| {
        let output = package.start(&package.path(program), &[], &["--package", "install"], "022");
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(json_of(&output)["directory"], package.path(&format!("data/asb/releases/{version}")));
        assert_eq!(names(package.path("data/asb")), ["install.json", "releases"]);
    };
    let extension = || tree(package.path("data/gnome-shell"));
    let state = || (tree(package.path("data/asb/releases/2.0.0")), extension(), tree(package.path("home")));
    install("source/scripts/asb", VERSION);
    let old = state();
    let (release, previous) = (package.path("data/asb/releases/2.0.0"), package.path("previous"));
    assert!(Command::new("cp").args(["-r", &release, &previous]).status().unwrap().success());
    // The programs of the archive are made up.
    fs::remove_file(package.path("previous/bin/asb")).unwrap();
    fs::hard_link(env!("CARGO_BIN_EXE_asb"), package.path("previous/bin/asb")).unwrap();
    for version in [VERSION, "2.0.1"] {
        write(package.path("source/package.json"), json!({ "name": "asb", "version": version }).to_string());
        write(package.path("source/src/build.txt"), "the new build\n");
        write(package.path("source/gnome-shell/extension.js"), "the new extension\n");
        install("source/scripts/asb", version);
        assert_ne!(extension(), old.1);
        install("previous/scripts/asb", VERSION);
        assert_eq!(state(), old, "{version}");
    }
}

/// Linux writes to no program that runs. 1.26.0 is a script, so it can write its own folder again.
#[test]
fn stage_writes_the_folder_of_its_own_program_again() {
    let package = Package::new();
    let folder = package.path("source");
    let before = tree(&folder);
    let output = package.command(&["--package", "stage", "source"], "022");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(json_of(&output), json!({ "directory": folder, "files": release_files(SYSTEM).len() }));
    let after = tree(&folder);
    assert_eq!(after.keys().cloned().collect::<Vec<_>>(), release_files(SYSTEM));
    // The running program is the real one, and the archive has a made-up one.
    assert_ne!(after["bin/asb"], before["bin/asb"]);
    assert_eq!(fs::read_to_string(package.path("source/bin/asb")).unwrap(), program_text(SYSTEM, "asb"));
}

/// A Git archive has the stamp; a checkout gets it from Git.
#[test]
fn the_build_stamp_comes_from_git_when_the_package_has_none() {
    let package = Package::new();
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let format = "$Format:%H %ct$\n";
    let stamp = |text: &str, git: &str| {
        write(package.path("source/src/build.txt"), text);
        write_program(package.path("programs/git"), &format!("#!/bin/sh\n{git}\n"));
        package.command(&["--package", "stage", "staged"], "022");
        fs::read_to_string(package.path("staged/src/build.txt")).unwrap()
    };
    let git = format!(
        "[ \"$*\" = 'log -1 --format=%H %ct' ] && [ \"$PWD\" = '{}' ] && echo {commit} 1790000000",
        package.path("source")
    );
    assert_eq!(stamp(format, &git), format!("{commit} 1790000000\n"));
    for bad in ["exit 1".into(), "echo fatal".into(), format!("echo {commit}"), format!("echo {commit} 1234567890123")]
    {
        assert_eq!(stamp(format, &bad), format, "{bad}");
    }
    let own = format!("{commit} 1700000000\n");
    assert_eq!(stamp(&own, &git), own);
}

/// The end of the program of a Node.js is the end of its check, also when it leaves a process that keeps its output open, and its other output does not count.
/// `gnome-shell` and `git` have no stderr that can count or keep ASB waiting.
#[test]
fn a_program_with_much_output_or_a_process_that_stays_stops_nothing() {
    let package = Package::new();
    let started = std::time::Instant::now();
    let stay = |redirect: &str| format!("sleep 60 {redirect} &\necho $! >> '{}'\n", package.path("stay"));
    // More than 1 MiB.
    let much = "printf '%2000000d' 1 >&2\n";
    let node = package.path("programs/node");
    let commit = "0123456789abcdef0123456789abcdef01234567";
    write_program(
        &node,
        &format!("#!/bin/sh\n{}{much}printf '%2000000d' 1\necho Version 24\nprintf '\\0/real/node\\0'\n", stay("")),
    );
    write_program(
        package.path("programs/gnome-shell"),
        &format!("#!/bin/sh\n{}{much}echo GNOME Shell 48.7\n", stay(">/dev/null")),
    );
    write_program(
        package.path("programs/git"),
        &format!("#!/bin/sh\n{}{much}echo {commit} 1790000000\n", stay(">/dev/null")),
    );
    write(package.path("source/src/build.txt"), "$Format:%H %ct$\n");
    for panel in ["added", "same"] {
        let output = package.command(&["--package", "install"], "022");
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let result = json_of(&output);
        assert_eq!((&result["nodeExecutable"], &result["panel"]), (&json!(node), &json!(panel)));
        let stamp = fs::read_to_string(package.path("data/asb/releases/2.0.0/src/build.txt")).unwrap();
        assert_eq!(stamp, format!("{commit} 1790000000\n"));
    }
    let check = json_of(&package.command(&["--package", "check"], "022"));
    assert_eq!((&check["nodeExecutable"], &check["gnomeShell"]), (&json!("/real/node"), &json!(48)));
    assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
    let left = fs::read_to_string(package.path("stay")).unwrap();
    assert_eq!(left.lines().count(), 8);
    assert!(Command::new("kill").args(left.lines()).status().unwrap().success());
}

/// `$(command -v node)`: the shell joins the entry of `PATH` and the name, and nothing makes the path simple. A path that is not absolute is the running program.
#[test]
fn a_node_on_the_path_keeps_the_text_of_its_entry() {
    let package = Package::new();
    write_program(package.path("node"), "#!/bin/sh\nprintf '\\0/real/node\\0'\n");
    fs::copy(package.path("node"), package.path("programs/node")).unwrap();
    let folder = package.path("programs");
    let (up, double) = (format!("{folder}/../programs"), format!("/{folder}"));
    let cases = [
        (folder.clone(), format!("{folder}/node")),
        (up.clone(), format!("{up}/node")),
        (double.clone(), format!("{double}/node")),
        (format!("programs:{folder}"), "/real/node".into()),
        (format!("source/../programs:{folder}"), "/real/node".into()),
        (format!(":{folder}"), "/real/node".into()),
        (format!("/nonexistent:{folder}"), format!("{folder}/node")),
    ];
    for (search, wanted) in cases {
        let output = package.command_with(&[("PATH", &search)], &["--package", "install"], "022");
        assert_eq!(json_of(&output)["nodeExecutable"], *wanted, "{search}: {}", stderr(&output));
        let launcher = fs::read_to_string(package.path("home/.local/bin/asb")).unwrap();
        assert!(launcher.contains(&format!("export ASB_NODE='{wanted}'\n")), "{search}");
        let record: Value = serde_json::from_slice(&fs::read(package.path("data/asb/install.json")).unwrap()).unwrap();
        assert_eq!(record["files"]["launcher"], sha256_hex(launcher.as_bytes()));
    }
}

/// One `mkdir` for each folder, so the first folder that is made keeps its mode, and the next one is the one in the error.
#[test]
fn a_umask_without_the_rights_of_the_owner_stops_the_install_at_its_second_folder() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    for umask in ["0177", "0777"] {
        let package = Package::new();
        let output = package.command(&["--package", "install"], umask);
        let error = format!("ASB install failed: EACCES: permission denied, mkdir '{}'\n", package.path("data/asb"));
        assert_eq!((output.status.code(), stderr(&output)), (Some(1), error), "{umask}");
        assert_eq!(mode(package.path("data")), if umask == "0177" { 0o600 } else { 0 });
        chmod(package.path("data"), 0o755);
        assert_eq!(names(package.path("data")), <[String; 0]>::default());
    }
}

/// The program that asks Git sends the signal, so it always comes during the copy.
#[test]
fn a_real_signal_cancels_the_install_with_its_code_and_keeps_the_previous_install() {
    // Only the first signal counts. The system can give two signals at the same moment in the other order.
    for (signal, second, code) in [("INT", "INT", 130), ("TERM", "TERM", 143), ("INT", "TERM", 130)] {
        for had_install in [false, true] {
            let package = Package::new();
            if had_install {
                assert_eq!(package.command(&["--package", "install"], "022").status.code(), Some(0));
            }
            let before = (package.data(), tree(package.path("home")));
            write(package.path("source/src/build.txt"), "$Format:%H %ct$\n");
            write_program(
                package.path("programs/git"),
                &format!("#!/bin/sh\nkill -s {signal} $PPID\nsleep 0.05\nkill -s {second} $PPID\n"),
            );
            let output = package.command(&["--package", "install"], "022");
            let error = format!("ASB install failed: ASB install cancelled by SIG{signal}.\n");
            assert_eq!((output.status.code(), stderr(&output)), (Some(code), error));
            assert!(output.stdout.is_empty());
            assert_eq!((package.data(), tree(package.path("home"))), before);
            assert!(!is_there(package.path("data/asb/.install-lock")));
            let releases: &[&str] = if had_install { &[VERSION] } else { &[] };
            assert_eq!(names(package.path("data/asb/releases")), releases);
        }
    }
}

/// `process.off`: after the install a signal ends the program again. A signal ends a stage at once, because only an install has the handlers.
#[test]
fn only_an_install_keeps_the_signals() {
    use std::os::unix::process::ExitStatusExt;
    let package = Package::new();
    write(package.path("source/src/build.txt"), "$Format:%H %ct$\n");
    write_program(package.path("programs/git"), "#!/bin/sh\nkill -s TERM $PPID\n");
    assert_eq!(package.command(&["--package", "stage", "staged"], "022").status.signal(), Some(15));
}

/// `tar` has the stderr of the build. The error text of Node.js has the same text, and the command prints it one more time.
#[test]
fn a_failed_program_of_the_build_shows_its_errors() {
    let package = Package::new();
    let failed = "#!/bin/sh\necho no output\necho it failed >&2\nexit 1\n";
    let build = || {
        let output = package.command(&["--package", "build"], "022");
        assert_eq!((output.status.code(), output.stdout.len()), (Some(1), 0));
        stderr(&output)
    };
    fs::remove_file(package.path("programs/tar")).unwrap();
    assert_eq!(build(), "ASB build failed: spawnSync tar ENOENT\n");
    write_program(package.path("programs/tar"), failed);
    let error = build();
    let start = "it failed\nASB build failed: Command failed: tar --format=gnu --gzip ";
    assert!(error.starts_with(start) && error.ends_with("\nit failed\n\nit failed\n"), "{error}");
    write_program(package.path("programs/tar"), "#!/bin/sh\nexit 1\n");
    assert!(build().ends_with(&format!(" asb-{VERSION}\n\n")), "{}", build());
}

#[test]
fn the_program_refuses_wrong_arguments_and_names_a_missing_archive_of_the_build() {
    let package = Package::new();
    let output = package.command(&["--package"], "022");
    let usage = "ASB package failed: Use: asb-package.mjs build|install|uninstall|check|stage <folder>\n";
    assert_eq!((output.status.code(), stderr(&output)), (Some(1), usage.into()));
    fs::remove_file(package.path("source/programs/win32-x64.tar.gz")).unwrap();
    let output = package.command(&["--package", "build"], "022");
    let error = "ASB build failed: Missing runtime file: programs/win32-x64.tar.gz\n";
    assert_eq!((output.status.code(), stderr(&output)), (Some(1), error.into()));
    assert_eq!(names(package.path("source/dist")), <[String; 0]>::default());
}
