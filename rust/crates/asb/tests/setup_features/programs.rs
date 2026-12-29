//! The real `asb` in a made-up package, with a made-up home. Its PATH has no program, or only made-up ones.

use std::fs;
use std::process::{Command, Stdio};

use asb_core::platform::Env;
use asb_core::process::start;
use tempfile::TempDir;

use super::fake::{Fake, write_program};

const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

/// A package with the files that the commands read.
pub struct Package(TempDir);

impl Package {
    pub fn new() -> Self {
        // Below `target`, because `asb` is a hard link.
        let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        for name in ["bin", "bridge/bin"] {
            fs::create_dir_all(folder.path().join(name)).unwrap();
            fs::hard_link(env!("CARGO_BIN_EXE_asb"), folder.path().join(name).join("asb")).unwrap();
        }
        for name in [
            "scripts/asb",
            ".agents/plugins/marketplace.json",
            "bridge/.codex-plugin/plugin.json",
            "bridge/dist/opencode.js",
            "bridge/agent-skills/opencode/bridge/SKILL.md",
            "bridge/agent-skills/claude/bridge/SKILL.md",
            "package.json",
        ] {
            let file = folder.path().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::copy(format!("{REPOSITORY}/{name}"), file).unwrap();
        }
        Self(folder)
    }

    pub fn root(&self) -> &str {
        self.0.path().to_str().unwrap()
    }
}

/// The exit code, stdout, and stderr. Nothing else of this process is in the environment.
pub fn run(package: &Package, args: &[&str], env: &Env) -> (i32, String, String) {
    let mut command = Command::new(format!("{}/bin/asb", package.root()));
    command.args(args).env_clear().envs(env).current_dir(&env["HOME"]);
    let child = start(command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())).unwrap();
    let output = child.wait_with_output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (output.status.code().unwrap(), text(output.stdout), text(output.stderr))
}

/// `asb-package.test.mjs:344`
#[test]
fn npm_postinstall_applies_defaults_only_to_a_global_install_with_its_own_launcher() {
    let folder = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(folder.path().to_str().unwrap());
    fs::create_dir(fake.path(".gemini")).unwrap();
    let hooks = fake.path(".gemini/config/hooks.json");
    let package = Package::new();
    let mut postinstall = |global: &str| {
        for (name, value) in [
            ("ASB_INSTALLED_LAUNCHER", "/other/asb"),
            ("npm_lifecycle_event", "postinstall"),
            ("npm_config_global", global),
        ] {
            fake.env.insert(name.to_owned(), value.to_owned());
        }
        run(&package, &["asb-features"], &fake.env)
    };
    assert_eq!(postinstall("false"), (0, String::new(), String::new()));
    assert!(!hooks.exists());
    let (code, out, err) = postinstall("true");
    if rustix::process::getuid().is_root() {
        assert!(out.starts_with("Skipped default features: running as root."));
        assert!(!hooks.exists());
        return;
    }
    assert_eq!((code, &*err), (0, ""));
    assert!(out.contains("Warning: Antigravity CLI sessions: ASB Bridge needs agy on PATH"), "{out}");
    let hooks = fs::read_to_string(hooks).unwrap();
    assert!(hooks.contains(&format!("'{}/scripts/asb' agent agy-hook", package.root())), "{hooks}");
}

/// The shim starts the same command for a person.
#[test]
fn the_shim_word_without_npm_is_the_features_command() {
    let folder = tempfile::tempdir().unwrap();
    let fake = Fake::new(folder.path().to_str().unwrap());
    let package = Package::new();
    let shim = run(&package, &["asb-features", "list", "--json"], &fake.env);
    assert_eq!(shim, run(&package, &["features", "list", "--json"], &fake.env));
    assert!(shim.0 == 0 && shim.1.starts_with(r#"{"features":[{"id":"bridge","#), "{shim:?}");
}

#[test]
fn asb_setup_adds_the_bridge_to_a_real_made_up_home_and_stops_before_the_service_without_openssl() {
    let folder = tempfile::tempdir().unwrap();
    let fake = Fake::new(folder.path().to_str().unwrap());
    let package = Package::new();
    fs::create_dir(fake.path(".claude")).unwrap();
    fs::create_dir(folder.path().join("bin")).unwrap();
    write_program(&format!("{}/bin/claude", fake.folder), "exit 0");
    let (code, out, err) = run(&package, &["setup", "--only", "bridge"], &fake.env);
    assert_eq!((code, &*err), (0, ""), "{out}");
    assert!(out.starts_with(&format!("Claude {}: installed\n", fake.path(".claude").display())), "{out}");
    assert!(fake.path(".claude/skills/bridge/SKILL.md").exists());
    let (code, out, _) = run(&package, &["setup", "--only", "bridge"], &fake.env);
    assert!(code == 0 && out.contains(": already installed\n"), "{out}");
    let (code, out, err) = run(&package, &["features", "remove", "bridge"], &fake.env);
    assert_eq!((code, &*out, &*err), (0, "ASB Bridge: Removed.\n", ""));
    assert!(!fake.path(".claude/skills/bridge").exists());
    let (code, out, err) = run(&package, &["setup", "--yes"], &fake.env);
    assert_eq!(code, 1);
    assert!(out.starts_with("ASB doctor: "), "{out}");
    assert!(err.starts_with("asb setup: The ASB engine cannot run on this system."), "{err}");
}

/// The program uses the top-bar functions of `asb::panel`: made-up `gnome-shell` and `gsettings` keep the list in a file.
#[test]
fn the_top_bar_goes_on_and_off_in_the_settings_of_gnome_shell() {
    let folder = tempfile::tempdir().unwrap();
    let fake = Fake::new(folder.path().to_str().unwrap());
    let package = Package::new();
    let features = |words: &[&str]| run(&package, &[&["features"], words].concat(), &fake.env);
    let state = || features(&["list"]).1.lines().find(|line| line.contains("GNOME top bar")).unwrap().to_owned();
    assert!(state().ends_with("Needs GNOME Shell 45 or later."), "{}", state());

    fs::create_dir(folder.path().join("bin")).unwrap();
    let program = |name: &str, body: &str| write_program(&format!("{}/bin/{name}", fake.folder), body);
    program("gnome-shell", "echo GNOME Shell 48.7");
    let list = fake.path("list");
    fs::write(&list, "['other@made-up']\n").unwrap();
    let list_file = list.display();
    program(
        "gsettings",
        &format!(
            "if [ $1 = get ]; then while read -r line; do echo \"$line\"; done < '{list_file}'; else echo \"$4\" > '{list_file}'; fi"
        ),
    );
    assert!(state().contains("off"), "{}", state());
    let (code, out, err) = features(&["add", "panel"]);
    assert_eq!((code, &*err), (0, ""));
    assert!(out.starts_with("GNOME top bar: Restart GNOME Shell to show it: "), "{out}");
    assert_eq!(fs::read_to_string(&list).unwrap(), "['other@made-up', 'asb@jamir-boop.github.io']\n");
    let link = fs::read_link(fake.path("data/gnome-shell/extensions/asb@jamir-boop.github.io")).unwrap();
    assert_eq!(link.to_str(), Some(&*format!("{}/gnome-shell", package.root())));
    assert!(!state().contains("off"), "{}", state());
    assert_eq!(features(&["remove", "panel"]), (0, "GNOME top bar: The top bar is off.\n".into(), String::new()));
    assert_eq!(fs::read_to_string(&list).unwrap(), "['other@made-up']\n");
    // `execFile` has no `stdio`, so more than 1 MiB of stderr is an error. `asb --package` ignores it.
    program("gnome-shell", "printf '%2000000d' 1 >&2; echo GNOME Shell 48.7");
    assert!(state().ends_with("Needs GNOME Shell 45 or later."), "{}", state());
}

#[test]
fn a_runtime_that_cannot_start_gives_the_error_text_of_the_other_errors() {
    let folder = tempfile::tempdir().unwrap();
    let fake = Fake::new(folder.path().to_str().unwrap());
    let package = Package::new();
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "ulimit -n 8; exec \"$0\" features list"]).arg(format!("{}/bin/asb", package.root()));
    let output = command.env_clear().envs(&fake.env).current_dir(fake.home()).output().unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!((output.status.code(), &*error), (Some(1), "EMFILE: too many open files, uv_loop_init\n"));
}
