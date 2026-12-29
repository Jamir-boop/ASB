//! The install, the launcher files, and the uninstall.

use std::os::unix::fs::symlink;

use asb::package::{PanelResult, check_runtime};

use super::*;

const FEATURES_LINE: &str =
    "Optional features (ASB Bridge, phone access, the top bar, and more): run asb features list.";
const UNINSTALLED: &str = "ASB settings, pins, and unread state were kept. Running ASB processes were not stopped. To remove the start at login, run ./scripts/asb service uninstall in this folder. To remove ASB Bridge from Codex, Claude Code, and OpenCode, run ./scripts/asb bridge uninstall --all.";

/// The install half of "release payloads are reproducible and ...". The build half is in `build.rs`.
#[test]
fn the_user_installer_preserves_other_files_and_asb_state() {
    let home = Home::with_board();
    let error =
        home.with(|options| package::install(&PackageOptions { system: "linux-riscv64", ..options }).unwrap_err());
    assert_eq!(error.to_string(), "ASB has no programs for this system: linux-riscv64.");
    assert_eq!(tree(home.path("data")), BTreeMap::new());

    let launcher = home.launcher();
    write(home.path("unrelated"), "User file\n");
    fs::create_dir_all(home.path("home/.local/bin")).unwrap();
    symlink(home.path("unrelated"), &launcher).unwrap();
    assert_eq!(home.install_error(), format!("ASB will not use a linked or non-file path: {launcher}"));
    assert_eq!(fs::read_to_string(home.path("unrelated")).unwrap(), "User file\n");
    fs::remove_file(&launcher).unwrap();
    write(&launcher, "#!/bin/sh\n# User launcher\n");
    assert_eq!(home.install_error(), format!("ASB will not replace this launcher: {launcher}"));
    fs::remove_file(&launcher).unwrap();
    write(home.data("applications/other.desktop"), "User launcher\n");
    fs::create_dir_all(home.data("icons")).unwrap();
    symlink(home.temporary.path(), home.data("icons/hicolor")).unwrap();
    let error = home.install_error();
    assert_eq!(
        error,
        format!("ASB will not write through a linked or non-directory path: {}", home.data("icons/hicolor"))
    );
    fs::remove_file(home.data("icons/hicolor")).unwrap();

    let settings =
        [("home/.config/asb/layout.json", "{\"columnWidth\":240}\n"), ("home/state/asb/pending.json", "{}\n")];
    for (file, text) in settings {
        write(home.path(file), text);
    }
    let result = home.install();
    assert_eq!((&result.directory, &result.launcher), (&home.release(), &launcher));
    assert_eq!(result.node_executable, Some(home.path("programs/node")));
    assert_eq!((result.panel, result.retained_backup), (PanelResult::None, None));
    assert_eq!(mode(&launcher), 0o755);
    assert_eq!(mode(home.record_file()), 0o600);
    assert!(fs::read_to_string(home.desktop()).unwrap().contains(&format!("Exec=\"{launcher}\"\n")));
    assert_eq!(home.managed(), ["launcher", "icon", "desktop"]);
    assert_eq!(home.feature_env.take().unwrap()["ASB_INSTALLED_LAUNCHER"], launcher);
    assert_eq!(home.lines.take(), [FEATURES_LINE]);
    assert!(home.warnings.take().is_empty());

    let first = tree(home.temporary.path());
    home.install();
    assert_eq!(tree(home.temporary.path()), first);
    assert_eq!(names(home.data("asb/releases")), [VERSION]);

    let removed = home.uninstall();
    assert_eq!(removed.removed, [home.release(), launcher.clone(), home.icon(), home.desktop()]);
    assert_eq!((removed.kept, removed.message), (vec![], UNINSTALLED));
    for (file, text) in settings {
        assert_eq!(fs::read_to_string(home.path(file)).unwrap(), text);
    }
    assert_eq!(tree(home.path("data")).into_keys().collect::<Vec<_>>(), ["applications/other.desktop"]);
    assert!(!is_there(&launcher) && !is_there(home.data("asb")));

    home.install();
    write(home.desktop(), "User replacement\n");
    assert_eq!(home.uninstall().kept, [home.desktop()]);
    assert_eq!(fs::read_to_string(home.desktop()).unwrap(), "User replacement\n");
    // The record stays for the file that ASB kept.
    assert_eq!(home.managed(), ["launcher", "icon", "desktop"]);
}

#[test]
fn a_release_has_the_programs_of_its_system_with_their_modes_and_hashes() {
    for system in ["linux-x64", "linux-arm64-musl"] {
        let home = Home { system, ..Home::new() };
        home.install();
        let release = home.release();
        let files = release_files(system);
        assert_eq!(tree(&release).into_keys().collect::<Vec<_>>(), files);
        let record = home.record();
        assert_eq!(record["releases"][VERSION].as_object().unwrap().len(), files.len());
        for file in &files {
            let path = format!("{release}/{file}");
            assert_eq!(mode(&path), if executable(file) { 0o755 } else { 0o644 }, "{file}");
            assert_eq!(record["releases"][VERSION][file], sha256_hex(&fs::read(&path).unwrap()), "{file}");
        }
        for name in program_names(system) {
            assert_eq!(fs::read_to_string(format!("{release}/bin/{name}")).unwrap(), program_text(system, name));
        }
        use std::os::unix::fs::MetadataExt;
        let inode = |file: &str| fs::metadata(format!("{release}/{file}")).unwrap().ino();
        assert_eq!(inode("bin/asb"), inode("bridge/bin/asb"));
    }
}

/// C-05 point 5: a package of the machine group has only the programs of one system.
#[test]
fn a_package_needs_the_right_programs_of_its_own_system() {
    let home = Home::new();
    let folder = home.path("source/programs");
    for system in SYSTEMS.iter().filter(|system| **system != SYSTEM) {
        fs::remove_file(format!("{folder}/{system}.tar.gz")).unwrap();
    }
    home.install();
    assert_eq!(names(home.data("asb/releases/2.0.0/programs")), ["linux-x64.tar.gz", "sha256.json"]);
    home.uninstall();

    let archive = format!("{folder}/linux-x64.tar.gz");
    let bytes = fs::read(&archive).unwrap();
    let damaged = "This file of the package is damaged: programs/linux-x64.tar.gz";
    fs::write(&archive, &bytes[1..]).unwrap();
    assert_eq!(home.install_error(), damaged);
    fs::write(&archive, &bytes).unwrap();
    for hashes in ["{}", "no JSON", "{\"linux-x64\":7}"] {
        write(format!("{folder}/sha256.json"), hashes);
        assert_eq!(home.install_error(), damaged, "{hashes}");
    }
    fs::remove_file(format!("{folder}/sha256.json")).unwrap();
    assert_eq!(home.install_error(), "Missing runtime file: programs/sha256.json");
    write(format!("{folder}/sha256.json"), json!({ "linux-x64": sha256_hex(b"no archive") }).to_string());
    fs::write(&archive, "no archive").unwrap();
    assert!(home.try_install().is_err());
    fs::remove_file(&archive).unwrap();
    assert_eq!(home.install_error(), "Missing runtime file: programs/linux-x64.tar.gz");
    fs::remove_file(home.path("source/scripts/asb.mjs")).unwrap();
    assert_eq!(home.install_error(), "Missing runtime file: scripts/asb.mjs");
    assert_eq!(tree(home.path("data")), BTreeMap::new());
    assert!(!is_there(home.launcher()) && !is_there(home.data("asb/.install-lock")));
}

/// C-07 point 5 and C-11 point 4: only the archive of the own system decides. The others come later from another machine of the group.
#[test]
fn a_wrong_archive_of_another_system_is_no_error_and_stays_out_of_the_install() {
    let home = Home::new();
    let archive = |system: &str| home.path(&format!("source/programs/{system}.tar.gz"));
    write(archive("win32-x64"), "damaged");
    fs::remove_file(archive("linux-arm64")).unwrap();
    symlink(archive("linux-x64"), archive("linux-arm64")).unwrap();
    fs::remove_file(archive("linux-x64-musl")).unwrap();
    fs::create_dir(archive("linux-x64-musl")).unwrap();
    chmod(archive("linux-arm64-musl"), 0);
    let is_root = rustix::process::geteuid().is_root();
    let mut wanted = vec!["linux-x64.tar.gz", "sha256.json"];
    if is_root {
        wanted.insert(0, "linux-arm64-musl.tar.gz");
    }
    home.install();
    assert_eq!(names(home.data("asb/releases/2.0.0/programs")), wanted);
    // The record has only the files that are there.
    home.install();
    assert_eq!(home.uninstall().kept, <[String; 0]>::default());

    fs::remove_file(archive("linux-x64")).unwrap();
    symlink(home.path("source/README.md"), archive("linux-x64")).unwrap();
    let error = format!("ASB will not use a linked or non-file path: {}", archive("linux-x64"));
    assert_eq!(home.install_error(), error);
}

#[test]
fn package_commands_reject_extra_arguments_before_checks_or_writes_and_install_skips_unavailable_defaults() {
    let home = Home::new();
    let staged = home.path("staged");
    let bridge = ["--bridge-codex-home", "--bridge-claude"];
    let refused: &[&[&str]] = &[
        &[],
        &["unknown"],
        &["constructor"],
        &["install", bridge[0]],
        &["install", bridge[0], &staged],
        &["install", bridge[0], ""],
        &["install", bridge[1]],
        &["install", "--all"],
        &["uninstall", bridge[1]],
        &["check", bridge[1]],
        &["stage"],
        &["stage", ""],
        &["stage", &staged, "extra"],
        &["stage", &staged, ""],
        &["build", ""],
        &["build", &staged],
        &["check", &staged],
        &[""],
    ];
    for args in refused {
        let command = args.first().filter(|command| !command.is_empty()).unwrap_or(&"package");
        let usage = "Use: asb-package.mjs build|install|uninstall|check|stage <folder>";
        assert_eq!(home.main(args), (1, vec![], vec![format!("ASB {command} failed: {usage}")]), "{args:?}");
        for folder in ["home", "data", "staged", "source/dist"] {
            assert!(!is_there(home.path(folder)), "{folder}");
        }
    }
    let (code, lines, warnings) = home.main(&["install"]);
    assert_eq!((code, lines[0].as_str(), lines.len()), (0, FEATURES_LINE, 2));
    let result = json!({
        "version": VERSION, "directory": home.release(), "launcher": home.launcher(),
        "nodeExecutable": home.path("programs/node"), "panel": "none"
    });
    assert_eq!(lines[1], serde_json::to_string_pretty(&result).unwrap());
    assert_eq!(warnings, ["ASB will run without its window: GTK 4 is not installed. Run asb doctor for details."]);
    assert_eq!(names(home.data("asb/releases")), [VERSION]);
    assert!(!is_there(home.data("asb/.install-lock")));

    let (code, lines, _) = home.main(&["uninstall"]);
    let result = json!({ "removed": [home.release(), home.launcher()], "kept": [], "message": UNINSTALLED });
    assert_eq!((code, lines), (0, vec![serde_json::to_string_pretty(&result).unwrap()]));
    let (code, lines, _) = home.main(&["uninstall"]);
    let message = "No per-user ASB install record was found. Settings were kept.";
    let result = json!({ "removed": [], "kept": [], "message": message });
    assert_eq!((code, lines), (0, vec![serde_json::to_string_pretty(&result).unwrap()]));
}

/// The install half of "package install and updates add the agy hook and Bridge, honor off and warn on failure": the features are of part 3C2.
#[test]
fn a_failure_of_the_default_features_is_a_warning() {
    let home = Home::with_board();
    let add = |_: &Env| Err(io::Error::other("Antigravity CLI sessions: agy mcp add failed."));
    home.with(|options| package::install(&PackageOptions { add_default_features: &add, ..options }).unwrap());
    assert_eq!(home.warnings.take(), ["Warning: Antigravity CLI sessions: agy mcp add failed."]);
    assert_eq!(home.lines.take(), [FEATURES_LINE]);
}

#[test]
fn the_install_check_refuses_without_the_engine_tier_and_continues_without_the_window() {
    let mut home = Home::with_panel();
    let real = fs::canonicalize(home.path("programs/node")).unwrap();
    fs::remove_file(home.path("programs/node")).unwrap();
    write_program(home.path("node 24"), "#!/bin/sh\n");
    symlink(home.path("node 24"), home.path("programs/node")).unwrap();
    let check = home.with(|options| check_runtime(&options).unwrap());
    assert_eq!((check.board_ok, check.gnome_shell), (false, 48.0));
    // The launcher gets the link, which stays right after an update of Node.js; the command prints the real file.
    assert_eq!(check.node_executable, Some(home.path("programs/node")));
    assert_eq!(
        check.node_program,
        Some(text(real.with_file_name("programs").parent().unwrap().with_file_name("node 24")))
    );
    let (code, lines, warnings) = home.main(&["check"]);
    let node = text(real.with_file_name("programs").parent().unwrap().parent().unwrap().join("node 24"));
    let result = json!({ "nodeExecutable": node, "pythonExecutable": null, "boardOk": false, "gnomeShell": 48 });
    assert_eq!((code, lines), (0, vec![serde_json::to_string_pretty(&result).unwrap()]));
    assert_eq!(warnings, ["ASB will run without its window: GTK 4 is not installed. Run asb doctor for details."]);
    home.board = "";
    assert!(home.with(|options| check_runtime(&options).unwrap()).board_ok);
    assert!(home.warnings.take().is_empty());

    fs::remove_file(home.path("programs/openssl")).unwrap();
    assert_eq!(home.install_error(), "openssl is not installed.");
    fs::remove_file(home.path("programs/xdg-open")).unwrap();
    let (code, _, warnings) = home.main(&["check"]);
    let both = "openssl is not installed. xdg-open is not installed (xdg-utils).";
    assert_eq!((code, warnings), (1, vec![format!("ASB check failed: {both}")]));
    for platform in [Platform::MacOs, Platform::Windows] {
        let error = home.with(|options| package::install(&PackageOptions { platform, ..options }).unwrap_err());
        assert_eq!(error.to_string(), "ASB needs Linux and Node.js 20 or later.");
    }
    assert!(!is_there(home.path("data")) && !is_there(home.path("home")));
}

#[test]
fn an_install_without_the_board_writes_no_icon_or_desktop_entry_and_uninstall_removes_the_rest() {
    let home = Home::new();
    let result = home.install();
    assert!(!is_there(home.icon()) && !is_there(home.desktop()));
    assert_eq!(home.managed(), ["launcher"]);
    let removed = home.uninstall();
    assert!(removed.kept.is_empty());
    assert_eq!(removed.removed, [result.directory, result.launcher.clone()]);
    assert!(!is_there(home.data("asb")) && !is_there(result.launcher));
}

#[test]
fn an_install_without_the_board_removes_the_icon_and_desktop_entry_of_a_board_install_but_keeps_an_edited_entry() {
    for is_edited in [false, true] {
        let mut home = Home::with_board();
        home.install();
        assert!(is_there(home.icon()) && is_there(home.desktop()));
        if is_edited {
            write(home.desktop(), "User edit.\n");
        }
        home.board = "No GTK.";
        let result = home.install();
        assert!(!is_there(home.icon()));
        assert_eq!(is_there(home.desktop()), is_edited);
        assert_eq!(home.managed(), ["launcher"]);
        let removed = home.uninstall();
        // An edited entry is not ASB's own: the uninstall keeps it and the install record.
        assert_eq!(removed.kept, Vec::from_iter(is_edited.then(|| home.desktop())));
        assert_eq!(removed.removed, [result.directory, result.launcher]);
        assert_eq!((is_there(home.desktop()), is_there(home.data("asb"))), (is_edited, is_edited));
    }
}

#[test]
fn an_older_release_stays_next_to_the_new_one_until_the_uninstall() {
    let home = Home::new();
    home.install();
    write(home.path("source/package.json"), "{\"version\":\"2.10.0\"}");
    let result = home.install();
    assert_eq!(result.version, "2.10.0");
    assert_eq!(names(home.data("asb/releases")), [VERSION, "2.10.0"]);
    let record = home.record();
    assert_eq!(record["version"], "2.10.0");
    assert_eq!(record["releases"].as_object().unwrap().keys().collect::<Vec<_>>(), [VERSION, "2.10.0"]);
    assert_eq!(home.uninstall().removed, [home.release(), result.directory, home.launcher()]);
}

#[test]
fn a_package_needs_its_version() {
    let home = Home::new();
    let refused = "ASB package version must use MAJOR.MINOR.PATCH.";
    let null = "Cannot read properties of null (reading 'version')";
    let cases = [
        ("{}", refused),
        ("[]", refused),
        ("7", refused),
        ("{\"version\":\"2.0\"}", refused),
        ("{\"version\":\"2.0.0-1\"}", refused),
        ("{\"version\":\"2.0.0\\n\"}", refused),
        ("{\"version\":\"\u{662}.0.0\"}", refused),
        ("{\"version\":2}", refused),
        ("null", null),
    ];
    for (package, error) in cases {
        write(home.path("source/package.json"), package);
        assert_eq!(home.install_error(), error, "{package}");
    }
    assert!(!is_there(home.path("data")));
}

#[test]
fn install_paths_must_be_absolute_and_have_no_control_characters() {
    let mut home = Home::new();
    let error = "Install paths must be absolute and have no control characters.";
    for folder in ["data", "./data", "/tmp/a\nb", "/tmp/\u{7f}"] {
        home.env["XDG_DATA_HOME"] = folder.into();
        assert_eq!(home.install_error(), error, "{folder:?}");
        assert_eq!(home.try_uninstall().unwrap_err().to_string(), error, "{folder:?}");
    }
    let no_home =
        home.with(|options| package::install(&PackageOptions { home: Err("No home."), ..options }).unwrap_err());
    assert_eq!(no_home.to_string(), "No home.");
    // Without XDG_DATA_HOME, the data folder is below the home folder.
    home.env["XDG_DATA_HOME"] = String::new();
    assert_eq!(home.install().directory, home.path("home/.local/share/asb/releases/2.0.0"));
}

/// C-11 point 15 of the allowed differences: the programs for the other machines of the group.
#[test]
fn uninstall_deletes_the_programs_for_other_machines_and_no_other_file_there() {
    let build = "0123456789abcdef0123456789abcdef01234567";
    let home = Home::new();
    let systems = home.data("asb/systems");
    let archive = format!("{systems}/{build}/linux-arm64.tar.gz");
    home.install();
    write(&archive, "archive");
    write(format!("{archive}.0123456789ab.tmp"), "half an archive");
    let removed = home.uninstall();
    assert_eq!(removed.removed, [home.release(), systems.clone(), home.launcher()]);
    assert!(!is_there(home.data("asb")));

    home.install();
    let foreign = [
        format!("{systems}/{build}/notes.txt"),
        format!("{archive}.my-backup"),
        format!("{archive}~"),
        format!("{archive}.tmp"),
        format!("{archive}.0123456789a.tmp"),
        format!("{archive}.0123456789AB.tmp"),
        format!("{archive}.0123456789ab.tmp.old"),
        format!("{systems}/{build}/linux-arm64.tar.gz2"),
        format!("{systems}/{build}/linux-riscv64.tar.gz"),
        format!("{systems}/other/linux-arm64.tar.gz"),
        format!("{systems}/file"),
    ];
    for file in foreign.iter().chain([&archive]) {
        write(file, "User file.\n");
    }
    let removed = home.uninstall();
    assert_eq!(removed.removed, [home.release(), archive.clone(), home.launcher()]);
    assert!(removed.kept.is_empty() && foreign.iter().all(is_there) && !is_there(&archive));
    // The folder of the user stays, and the record goes, because ASB kept no file of its own.
    assert_eq!(names(home.data("asb")), ["systems"]);

    // The record stays for an archive that ASB cannot delete.
    if !rustix::process::geteuid().is_root() {
        home.install();
        write(&archive, "archive");
        chmod(format!("{systems}/{build}"), 0o555);
        let result = home.uninstall();
        chmod(format!("{systems}/{build}"), 0o755);
        assert_eq!((result.kept, is_there(home.record_file())), (vec![archive.clone()], true));
        assert_eq!(home.uninstall().removed, std::slice::from_ref(&archive));
    }

    home.install();
    fs::remove_dir_all(&systems).unwrap();
    write(home.path(&format!("outside/{build}/linux-arm64.tar.gz")), "User file.\n");
    symlink(home.path("outside"), &systems).unwrap();
    home.uninstall();
    assert_eq!(tree(home.path("outside")).len(), 1);
    assert!(is_there(&systems));
}

#[test]
fn a_folder_that_cannot_be_written_gives_back_the_previous_install() {
    // Root can write to each folder.
    if rustix::process::geteuid().is_root() {
        return;
    }
    for had_install in [false, true] {
        let mut home = Home { gnome_shell: "GNOME Shell 48.7\n", ..Home::with_board() };
        if had_install {
            home.install();
        }
        write(home.path("source/gnome-shell/model.js"), "New.\n");
        write(home.path("source/README.md"), "New.\n");
        home.env["ASB_NODE"] = home.path("programs/openssl");
        // The desktop entry comes after the launcher and the extension.
        fs::create_dir_all(home.data("applications")).unwrap();
        fs::remove_file(home.desktop()).ok();
        let before = tree(home.path("data"));
        chmod(home.data("applications"), 0o555);
        let error = home.install_error();
        chmod(home.data("applications"), 0o755);
        assert!(error.starts_with("EACCES: permission denied, open '"), "{error}");
        assert_eq!(tree(home.path("data")), before);
        assert_eq!(is_there(home.launcher()), had_install);
        assert!(!is_there(home.data("asb/.install-lock")));
        if had_install {
            let launcher = fs::read_to_string(home.launcher()).unwrap();
            assert!(launcher.contains(&home.path("programs/node")), "{launcher}");
        }
    }
}

#[test]
fn a_release_folder_that_cannot_be_written_gives_an_error_with_the_name_of_the_staging_folder() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let home = Home::new();
    let releases = home.data("asb/releases");
    fs::create_dir_all(&releases).unwrap();
    chmod(&releases, 0o555);
    let error = home.install_error();
    chmod(&releases, 0o755);
    let name = error.strip_prefix(&format!("EACCES: permission denied, mkdtemp '{releases}/.install-"));
    let name = name.and_then(|name| name.strip_suffix('\'')).unwrap_or_else(|| panic!("{error}"));
    assert!(name.len() == 6 && name != "XXXXXX" && name.bytes().all(|byte| byte.is_ascii_alphanumeric()), "{error}");
}

/// The replaced release goes last, and an install is complete without it.
#[test]
fn a_replaced_release_that_cannot_be_deleted_stays_as_a_backup() {
    let home = Home::new();
    home.install();
    let locked = home.release() + "/scripts";
    chmod(&locked, 0o555);
    let result = home.install();
    if rustix::process::geteuid().is_root() {
        return;
    }
    let backup = result.retained_backup.unwrap();
    assert!(backup.starts_with(&format!("{}.previous-", home.release())), "{backup}");
    chmod(format!("{backup}/scripts"), 0o755);
    let (_, lines, _) = home.main(&["install"]);
    assert!(!lines[1].contains("retainedBackup"));
    assert_eq!(home.uninstall().kept, <[String; 0]>::default());
    assert!(is_there(backup));
}

/// `test/machine-update.test.mjs:468`. The copy is the one of the updater, and `program.rs` starts the installer of such a copy.
#[test]
fn the_real_installer_installs_the_old_copy_over_the_same_version_and_over_a_higher_version() {
    const ICON: &str = "assets/icons/local.asb.AgentSwitchBoard.svg";
    let mut home = Home { gnome_shell: "GNOME Shell 48.7\n", ..Home::with_board() };
    let source = |name: &str, version: &str| {
        let folder = home.path(name);
        write_source(Path::new(&folder), version);
        // The installer also writes the last two outside the release folder.
        for file in ["src/build.txt", ICON, "gnome-shell/extension.js"] {
            write(format!("{folder}/{file}"), name);
        }
        folder
    };
    let (old, same, higher) = (source("old", VERSION), source("same", VERSION), source("higher", "99.0.0"));
    let read = |file: String| fs::read_to_string(file).unwrap();
    home.source = old;
    home.install();
    let launcher = read(home.launcher());
    let previous = home.path("previous");
    assert!(Command::new("cp").args(["-r", &home.release(), &previous]).status().unwrap().success());
    for (name, folder) in [("same", &same), ("higher", &higher)] {
        home.source.clone_from(folder);
        home.install();
        assert_eq!((read(home.panel("extension.js")), read(home.icon())), (name.to_owned(), name.to_owned()));
        assert_eq!(read(home.launcher()) == launcher, name == "same");
        home.source.clone_from(&previous);
        home.install();
        assert_eq!(read(home.launcher()), launcher);
        assert_eq!((read(home.panel("extension.js")), read(home.icon())), ("old".to_owned(), "old".to_owned()));
        assert_eq!(tree(home.release()), tree(&previous), "{name}");
    }
    // An edited release folder stops the install before it replaces a file.
    write(format!("{}/README.md", home.release()), "edited");
    home.source = same;
    assert_eq!(home.install_error(), "ASB will not replace an edited release file: README.md");
    assert_eq!(read(format!("{}/src/build.txt", home.release())), "old");
}
