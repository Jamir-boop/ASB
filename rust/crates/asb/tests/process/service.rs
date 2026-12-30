//! `asb service` as a program in a login with a user manager (`asb-service.test.mjs`). `systemctl` is made up, and the engine is real.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use rustix::process::Signal;

use crate::support::{End, World, signal};

const DETECT: [&str; 2] = ["--user show-environment", "--user is-active graphical-session.target"];
const ENABLE: [&str; 3] =
    ["--user daemon-reload", "--user enable --now asb.service", "--user enable asb-session.service"];
const DISABLE: [&str; 4] = [
    "--user disable --now asb-session.service",
    "--user daemon-reload",
    "--user disable --now asb.service",
    "--user daemon-reload",
];
const UNIT: &str = "h/config/systemd/user/asb.service";
const SESSION_UNIT: &str = "h/config/systemd/user/asb-session.service";
/// It writes each call to `FAKE_LOG`.
const SYSTEMCTL: &str = "#!/bin/sh
echo \"$*\" >>\"$FAKE_LOG\"
case \"$2\" in is-active) echo active ;; show) echo 1 ;; esac
";

fn world() -> World {
    let world = World::new();
    let systemctl = world.path("bin/systemctl");
    fs::remove_file(&systemctl).unwrap();
    fs::write(&systemctl, SYSTEMCTL).unwrap();
    fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(world.path(UNIT).parent().unwrap()).unwrap();
    world
}

fn service(world: &World, word: &str) -> End {
    world.launch(&["service", word]).end()
}

fn done(stdout: &str) -> End {
    End { code: Some(0), signal: None, stdout: stdout.to_owned(), stderr: String::new() }
}

/// The calls of `systemctl` since the last look.
fn calls(world: &World) -> Vec<String> {
    let calls = world.log().lines().map(str::to_owned).collect();
    let _ = fs::remove_file(world.path("fake.log"));
    calls
}

/// 188 and 206
#[test]
fn install_and_uninstall_write_and_delete_the_units_and_call_systemctl_in_the_order_of_the_contract() {
    let mut world = world();
    let own = world.path("pkg/scripts/asb").to_str().unwrap().to_owned();
    let installed = world.path("usr-bin-asb").to_str().unwrap().to_owned();
    fs::copy(&own, &installed).unwrap();
    for launcher in [own, installed] {
        assert_eq!(service(&world, "install"), done("ASB user service is installed and started.\n"));
        assert_eq!(calls(&world), [&DETECT[..], &ENABLE].concat());
        for (file, word) in [(UNIT, "run"), (SESSION_UNIT, "session-start")] {
            let text = fs::read_to_string(world.path(file)).unwrap();
            assert!(
                text.split("[Service]").next().unwrap().contains(&format!("ConditionFileIsExecutable={launcher}\n"))
            );
            assert!(text.contains(&format!("ExecStart={launcher} service {word}\n")), "{text}");
        }
        let lines = "ASB session service is removed.\nASB user service is removed.\n";
        assert_eq!(service(&world, "uninstall"), done(lines));
        assert_eq!(calls(&world), DISABLE);
        assert!(!world.path(UNIT).exists() && !world.path(SESSION_UNIT).exists());
        // The next round is the one of an installed package.
        let installed = world.path("usr-bin-asb").to_str().unwrap().to_owned();
        world.set(&[("ASB_INSTALLED_LAUNCHER", &installed)]);
    }
}

/// 389
#[test]
fn the_launcher_gives_the_status_of_the_user_service() {
    let world = world();
    assert_eq!(service(&world, "status"), done("active\nRuntime file: missing or invalid.\n"));
    assert_eq!(calls(&world), [&DETECT[..], &["--user is-active asb.service"]].concat());
}

/// 434
#[test]
fn service_run_removes_its_record_on_each_signal() {
    for kind in [Signal::TERM, Signal::INT] {
        let world = World::new();
        let engine = world.launch(&["service", "run"]);
        engine.wait_for_stdout("ASB service: ");
        let record = world.record().unwrap();
        assert_eq!((record.pid, record.port), (engine.pid, world.port));
        signal(engine.pid, kind);
        let end = engine.end();
        assert_eq!((end.code, &*end.stderr), (Some(0), ""));
        assert!(!world.path("h/run/asb/service.json").exists());
    }
}
