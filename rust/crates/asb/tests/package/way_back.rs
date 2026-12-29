//! The way back of an update to 1.26.0 on a PC with no Node.js, where the installer of 1.26.0 cannot run: ASB puts the files back itself.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use asb::updater::{NOT_BACK, UpdatePlan, UpdaterTools, WENT_BACK, run_update};
use asb_core::js::parse_lossless;

use super::*;

const OLD_BUILD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEW_BUILD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// An install of this version with no programs, as 1.26.0 leaves it.
fn install_old(home: &mut Home, version: &str) {
    let source = home.path("old-source");
    write_source(Path::new(&source), version);
    write(format!("{source}/src/build.txt"), "the old build\n");
    let new_source = std::mem::replace(&mut home.source, source);
    home.install();
    home.source = new_source;
    let mut record = home.record();
    let files = record["releases"][version].as_object_mut().unwrap();
    files.retain(|file, _| {
        let is_program = file.starts_with("bin/") || file.starts_with("bridge/bin/") || file.starts_with("programs/");
        if is_program {
            fs::remove_file(home.data(&format!("asb/releases/{version}/{file}"))).unwrap();
        }
        !is_program
    });
    for folder in ["bin", "bridge/bin", "programs"] {
        fs::remove_dir(home.data(&format!("asb/releases/{version}/{folder}"))).unwrap();
    }
    write(home.record_file(), serde_json::to_vec(&record).unwrap());
}

/// Updates to a version whose engine never answers. `after_install` changes something between the install and the way back. The result is the error of the
/// state.
fn update(home: &mut Home, version: &str, after_install: impl Fn(&Home) + Send) -> String {
    let directory = home.path("update");
    home.source = format!("{directory}/{NEW_BUILD}/package");
    write_source(Path::new(&home.source), VERSION);
    let plan = json!({
        "kind": "user", "root": home.data(&format!("asb/releases/{version}")), "launcher": home.launcher(), "directory": directory,
        "build": NEW_BUILD, "from": OLD_BUILD, "pid": 1,
    });
    let plan = UpdatePlan::read(&parse_lossless(&plan.to_string()).unwrap()).unwrap();
    fs::create_dir_all(home.path("proc")).unwrap();
    let now = Cell::new(0);
    let launcher = home.launcher();
    let old_launcher = fs::read(&launcher).unwrap();
    let is_old = || fs::read(&launcher).unwrap() == old_launcher;
    let has_new = AtomicBool::new(false);
    let (env, user_home, proc_root) = (home.env.clone(), home.path("home"), home.path("proc"));
    // The updater wants a runner for many threads.
    let install = Mutex::new((&mut *home, after_install));
    let run = |program: &str, args: &[&str], _: &RunOptions| {
        assert!(!program.contains("node"), "{program} {args:?}");
        if args == ["--package", "install"] {
            let install = install.lock().unwrap();
            assert_eq!(program, format!("{}/scripts/asb", install.0.source));
            install.0.install();
            has_new.store(true, Ordering::Relaxed);
            (install.1)(install.0);
        }
        output("")
    };
    let is_done = run_update(
        &plan,
        UpdaterTools {
            platform: Platform::Linux,
            env: &env,
            home: &user_home,
            system: SYSTEM,
            node: None,
            run: &run,
            start: &|_| panic!("No board was open."),
            kill: &|_, _| panic!("No process is there."),
            engine_build: &|| (has_new.load(Ordering::Relaxed) && is_old()).then(|| OLD_BUILD.to_owned()),
            exists: &|_| false,
            now: &|| now.get(),
            sleep: &|time| now.set(now.get() + time.as_millis() as i64),
            proc_root: &proc_root,
            log: &|line| println!("{line}"),
        },
    )
    .unwrap();
    assert!(!is_done && has_new.into_inner());
    assert_eq!(names(&directory), ["state.json"]);
    let state: Value = serde_json::from_slice(&fs::read(format!("{directory}/state.json")).unwrap()).unwrap();
    state["error"].as_str().unwrap().to_owned()
}

fn everything(home: &Home) -> [BTreeMap<String, String>; 2] {
    [tree(home.path("data")), tree(home.path("home"))]
}

#[test]
fn an_update_goes_back_to_1_26_with_no_node_js() {
    // The new version has its own folder, or it has the folder of the old one.
    for version in ["1.26.0", VERSION] {
        for mut home in [Home::new(), Home::with_board(), Home::with_panel()] {
            install_old(&mut home, version);
            let before = everything(&home);
            assert_eq!(update(&mut home, version, |_| ()), WENT_BACK);
            assert_eq!(everything(&home), before);
        }
    }
}

#[test]
fn the_way_back_removes_the_files_that_only_the_new_version_has() {
    let mut home = Home::new();
    install_old(&mut home, "1.26.0");
    let before = everything(&home);
    // GNOME Shell and GTK came after the old install.
    (home.gnome_shell, home.board) = ("GNOME Shell 48.7\n", "");
    let has_all = |home: &Home| assert!(is_there(home.panel("extension.js")) && is_there(home.desktop()));
    assert_eq!(update(&mut home, "1.26.0", has_all), WENT_BACK);
    assert_eq!(everything(&home), before);
}

#[test]
fn the_way_back_replaces_no_file_that_the_user_changed_after_the_install() {
    for name in ["home/.local/bin/asb", "data/asb/releases/2.0.0/package.json"] {
        let mut home = Home::new();
        install_old(&mut home, "1.26.0");
        assert_eq!(update(&mut home, "1.26.0", |home| write(home.path(name), "of the user\n")), NOT_BACK);
        assert_eq!(fs::read_to_string(home.path(name)).unwrap(), "of the user\n");
        assert!(is_there(home.release()));
        assert!(!is_there(home.data("asb/.install-lock")));
    }
}

/// The update must not end between the old and the new state, as the installer of 1.26.0 does not.
#[test]
fn a_way_back_that_fails_leaves_the_new_install() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let after = Mutex::new(None);
    // The launcher is back already when the icon fails.
    let mut home = Home::with_board();
    install_old(&mut home, "1.26.0");
    let icons = home.data("icons/hicolor/scalable/apps");
    let close = |home: &Home| {
        chmod(&icons, 0o555);
        *after.lock().unwrap() = Some(everything(home));
    };
    assert_eq!(update(&mut home, "1.26.0", close), NOT_BACK);
    chmod(&icons, 0o755);
    assert_eq!(Some(everything(&home)), after.lock().unwrap().take());
    assert_eq!(names(home.data("asb")), ["install.json", "releases"]);
    assert_eq!(names(home.data("asb/releases")), ["1.26.0", "2.0.0"]);

    // With no record the new release has no owner, so it stays.
    let mut home = Home::new();
    install_old(&mut home, VERSION);
    let lose = |home: &Home| {
        fs::remove_file(home.record_file()).unwrap();
        *after.lock().unwrap() = Some(everything(home));
    };
    assert_eq!(update(&mut home, VERSION, lose), NOT_BACK);
    assert_eq!(Some(everything(&home)), after.lock().unwrap().take());
    assert_eq!(
        (names(home.data("asb")), names(home.data("asb/releases"))),
        (vec!["releases".into()], vec![VERSION.into()])
    );
}

/// 1.26.0 renames the old release and deletes it later, so a folder that keeps its files is in the way of nothing.
#[test]
fn a_release_that_cannot_be_deleted_does_not_stop_the_way_back() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    for version in ["1.26.0", VERSION] {
        let mut home = Home::new();
        install_old(&mut home, version);
        let before = everything(&home);
        let folder = home.data(&format!("asb/releases/{version}/src"));
        assert_eq!(update(&mut home, version, |_| chmod(&folder, 0o555)), WENT_BACK);
        assert_eq!(mode(&folder), 0o755);
        let left = names(home.data("asb/releases"));
        let [first, rest] = &left[..] else { panic!("{left:?}") };
        assert!(first == version && rest.starts_with(&format!("{version}.previous-")), "{left:?}");
        let rest = home.data(&format!("asb/releases/{rest}"));
        chmod(format!("{rest}/src"), 0o755);
        fs::remove_dir_all(rest).unwrap();
        assert_eq!(everything(&home), before);
    }
}
