//! The top-bar extension for GNOME Shell: its files in an install, and its switch.

use std::os::unix::fs::symlink;
use std::sync::Mutex;
use std::time::Duration;

use asb::package::PanelResult;
use asb::panel::{
    PANEL_UUID, disable_panel, enable_panel, enabled_extensions, exec_file_options, format_string_list,
    gnome_shell_major, parse_string_list,
};
use asb_core::package_files::panel_files;
use asb_core::process::Input;

use super::*;

fn has_panel_record(home: &Home) -> bool {
    home.managed().iter().any(|key| key.starts_with("panel/"))
}

fn kept_warning(home: &Home) -> String {
    let folder = home.data("gnome-shell/extensions/asb@jamir-boop.github.io");
    format!("ASB kept a GNOME Shell extension that it does not own: {folder}")
}

const BOARD_WARNING: &str = "ASB will run without its window: GTK 4 is not installed. Run asb doctor for details.";

/// The file names are in a test of `asb-core`.
#[test]
fn npm_ships_the_folder_of_the_panel() {
    assert_eq!(PANEL_UUID, "asb@jamir-boop.github.io");
    let package = fs::read(Path::new(REPOSITORY).join("package.json")).unwrap();
    let package: Value = serde_json::from_slice(&package).unwrap();
    let files = package["files"].as_array().unwrap();
    for name in panel_files() {
        assert!(files.contains(&json!(format!("gnome-shell/{name}"))));
    }
}

#[test]
fn panel_installs_add_keep_identical_bytes_and_update_changed_source_bytes_with_owned_digests_and_modes() {
    let home = Home::with_panel();
    assert_eq!(home.install().panel, PanelResult::Added);
    let mut keys = vec!["launcher".to_owned()];
    keys.extend(panel_files().map(|name| format!("panel/{name}")));
    assert_eq!(home.managed(), keys);
    let record = home.record();
    for name in panel_files() {
        let bytes = fs::read(home.path(&format!("source/gnome-shell/{name}"))).unwrap();
        assert_eq!(fs::read(home.panel(name)).unwrap(), bytes);
        assert_eq!(mode(home.panel(name)), 0o644);
        assert_eq!(record["files"][format!("panel/{name}")], sha256_hex(&bytes));
    }
    assert_eq!(home.install().panel, PanelResult::Same);
    write(home.path("source/gnome-shell/model.js"), "Changed source.\n");
    assert_eq!(home.install().panel, PanelResult::Updated);
    assert_eq!(fs::read_to_string(home.panel("model.js")).unwrap(), "Changed source.\n");
    assert_eq!(home.record()["files"]["panel/model.js"], sha256_hex(b"Changed source.\n"));
}

#[test]
fn old_or_absent_gnome_shell_does_not_install_the_panel_and_removes_only_owned_previous_files() {
    for old in ["GNOME Shell 44.9\n", ""] {
        let mut home = Home::new();
        let mut install = |gnome_shell| {
            home.gnome_shell = gnome_shell;
            home.install().panel
        };
        const NEW: &str = "GNOME Shell 48.7\n";
        assert_eq!(
            [install(old), install(NEW), install(old)],
            [PanelResult::None, PanelResult::Added, PanelResult::None]
        );
        assert!(!is_there(home.panel("")));
        home.gnome_shell = NEW;
        home.install();
        write(home.panel("foreign.txt"), "Foreign.\n");
        home.gnome_shell = old;
        home.install();
        assert_eq!(names(home.panel("")), ["foreign.txt"]);
        assert!(!has_panel_record(&home));
    }
}

/// `Number.isInteger`: a version with so many digits is Infinity.
#[test]
fn a_gnome_shell_version_that_is_no_number_does_not_install_the_panel() {
    for (digits, wanted) in [(308, PanelResult::Added), (309, PanelResult::None), (400, PanelResult::None)] {
        let version = format!("GNOME Shell {}.1\n", "9".repeat(digits));
        let home = Home { gnome_shell: version.leak(), ..Home::new() };
        assert_eq!(home.install().panel, wanted, "{digits}");
        assert_eq!(is_there(home.panel("")), wanted == PanelResult::Added);
        let (_, lines, _) = home.main(&["check"]);
        assert_eq!(lines[0].contains("\"gnomeShell\": null"), wanted == PanelResult::None, "{}", lines[0]);
    }
}

#[test]
fn an_unowned_panel_file_prevents_all_panel_writes_and_prints_one_warning() {
    for has_install in [false, true] {
        let home = Home::with_panel();
        if has_install {
            home.install();
            home.warnings.take();
        }
        write(home.panel("metadata.json"), "Foreign metadata.\n");
        let before = tree(home.panel(""));
        assert_eq!(home.install().panel, PanelResult::Kept);
        assert_eq!(home.warnings.take(), [BOARD_WARNING.to_owned(), kept_warning(&home)]);
        assert_eq!(tree(home.panel("")), before);
        assert!(!has_panel_record(&home));
    }
}

#[test]
fn panel_uninstall_removes_owned_files_and_empty_folders_but_keeps_an_edited_file_and_manifest() {
    for is_edited in [false, true] {
        let home = Home::with_panel();
        home.install();
        let file = home.panel("model.js");
        if is_edited {
            write(&file, "User edit.\n");
        }
        let result = home.uninstall();
        assert_eq!(result.kept, Vec::from_iter(is_edited.then(|| file.clone())));
        for name in panel_files().map(|name| home.panel(name)).filter(|name| !(is_edited && *name == file)) {
            assert!(result.removed.contains(&name) && !is_there(name));
        }
        assert!(!is_there(home.panel("icons")));
        assert_eq!((is_there(home.panel("")), is_there(home.record_file())), (is_edited, is_edited));
        if is_edited {
            assert_eq!(fs::read_to_string(file).unwrap(), "User edit.\n");
        }
    }
}

#[test]
fn panel_uninstall_keeps_linked_folders_and_their_outside_empty_icons_folder() {
    let home = Home::with_panel();
    let outside = home.path("outside");
    fs::create_dir_all(format!("{outside}/icons")).unwrap();
    home.install();
    let folder = home.data(&format!("gnome-shell/extensions/{PANEL_UUID}"));
    fs::remove_dir_all(&folder).unwrap();
    symlink(&outside, &folder).unwrap();
    assert_eq!(home.uninstall().kept, panel_files().map(|name| home.panel(name)).collect::<Vec<_>>());
    assert_eq!(names(outside), ["icons"]);
    assert!(fs::symlink_metadata(folder).unwrap().is_symlink() && is_there(home.record_file()));
}

/// The new release goes away during the last write steps, so the icon has no source any more.
#[test]
fn a_failure_after_panel_writes_removes_new_files_or_restores_every_previous_byte() {
    for had_install in [false, true] {
        let home = Home::with_panel();
        if had_install {
            home.install();
        }
        let before = tree(home.path("data"));
        write(home.path("source/gnome-shell/model.js"), "Update to roll back.\n");
        let is_moved = std::cell::Cell::new(false);
        let stop = || {
            // The last step before the record: the extension has its new file.
            if !is_moved.get() && fs::read(home.panel("model.js")).is_ok_and(|bytes| bytes == b"Update to roll back.\n")
            {
                is_moved.set(true);
                fs::rename(home.release(), home.path("moved")).unwrap();
            }
            None
        };
        let error =
            home.with(|options| package::install(&PackageOptions { stop_signal: Some(&stop), ..options })).unwrap_err();
        assert!(error.to_string().starts_with("ENOENT: no such file or directory"), "{error}");
        assert!(is_moved.get());
        assert_eq!(tree(home.path("data")), before);
        assert_eq!(is_there(home.launcher()), had_install);
    }
}

#[test]
fn panel_manifest_paths_and_hashes_reject_traversal_before_removal() {
    let home = Home::with_panel();
    home.install();
    let record = home.record();
    let hash = "a".repeat(64);
    for (key, hash) in [("panel/../outside", &*hash), ("panel//outside", &hash), ("panel/model.js", "invalid")] {
        let mut record = record.clone();
        record["files"][key] = json!(hash);
        write(home.record_file(), record.to_string());
        let error = home.try_uninstall().unwrap_err().to_string();
        assert_eq!(error, format!("Invalid ASB install record: {}", home.record_file()));
        assert!(is_there(home.panel("model.js")) && is_there(home.launcher()));
    }
}

#[test]
fn install_keeps_a_linked_panel_path_and_continues_without_panel_ownership() {
    for kind in ["extension", "parent", "file", "old-shell"] {
        let mut home = Home::with_panel();
        if kind == "old-shell" {
            home.gnome_shell = "GNOME Shell 44.0";
        }
        let extensions = home.data("gnome-shell/extensions");
        let linked = match kind {
            "file" => home.panel("metadata.json"),
            "parent" => extensions,
            _ => format!("{extensions}/{PANEL_UUID}"),
        };
        let outside = home.path("outside");
        if kind == "file" {
            write(&outside, "Outside file.\n");
        } else {
            fs::create_dir_all(format!("{outside}/icons")).unwrap();
        }
        fs::create_dir_all(Path::new(&linked).parent().unwrap()).unwrap();
        symlink(&outside, &linked).unwrap();
        let wanted = if kind == "old-shell" { PanelResult::None } else { PanelResult::Kept };
        assert_eq!(home.install().panel, wanted, "{kind}");
        assert_eq!(home.warnings.take(), [BOARD_WARNING.to_owned(), kept_warning(&home)]);
        assert!(fs::symlink_metadata(&linked).unwrap().is_symlink());
        assert!(!has_panel_record(&home));
        if kind == "file" {
            assert_eq!(names(home.panel("")), ["metadata.json"]);
        } else {
            assert_eq!(names(&outside), ["icons"]);
        }
        home.uninstall();
        assert!(is_there(&outside) && is_there(&linked), "{kind}");
    }
}

/// The settings of GNOME Shell are not a matter of the installer: it starts no `gsettings`.
#[test]
fn main_leaves_the_panel_setting_alone_on_first_install_and_upgrade_on_gnome_46() {
    let home = Home { gnome_shell: "GNOME Shell 46.0", ..Home::new() };
    let calls = Mutex::new(Vec::new());
    let run = |program: &str, _: &[&str], options: &RunOptions| {
        // `stdio: ['ignore', 'pipe', 'ignore']`
        let limit = (program == "gnome-shell").then_some(Duration::from_secs(5));
        assert_eq!((options.input, options.ignore_stderr, options.timeout), (Input::Empty, true, limit), "{program}");
        calls.lock().unwrap().push(program.to_owned());
        output("GNOME Shell 46.0")
    };
    let last_line = || {
        let code = home.with(|options| package::main(&["install"], &PackageOptions { run: &run, ..options }));
        assert_eq!(code, 0);
        home.lines.take().pop().unwrap()
    };
    let added = "ASB added its top-bar extension. It is off. To turn it on, run: asb features add panel";
    assert_eq!(last_line(), added);
    write(home.path("source/gnome-shell/model.js"), "Updated.");
    let changed = "The ASB top-bar extension changed. GNOME Shell loads the new version when it starts again.";
    assert_eq!(last_line(), changed);
    assert!(last_line().ends_with("\n}"));
    // The shell looks for a Node.js.
    assert_eq!(calls.into_inner().unwrap(), ["/bin/sh", "gnome-shell"].repeat(3));
}

#[test]
fn gnome_shell_major_detection_uses_only_its_injected_runner_with_a_five_second_timeout() {
    let major = |stdout: &'static str| {
        let run = move |program: &str, args: &[&str], options: &RunOptions| {
            assert_eq!((program, args), ("gnome-shell", &["--version"][..]));
            assert_eq!(*options, exec_file_options());
            output(stdout)
        };
        gnome_shell_major(&run, &exec_file_options())
    };
    assert_eq!(major("GNOME Shell 48.7\n"), 48.0);
    assert_eq!(major("GNOME Shell 45.0"), 45.0);
    assert_eq!(major("GNOME Shell 3.38.6"), 3.0);
    assert_eq!(major("nothing"), 0.0);
    assert_eq!(gnome_shell_major(&|_, _, _| Err(RunError::default()), &exec_file_options()), 0.0);
}

#[test]
fn g_variant_string_arrays_parse_quotes_and_escapes_and_reject_malformed_text() {
    let list = |items: &[&str]| Some(items.iter().map(|item| (*item).to_owned()).collect::<Vec<_>>());
    for text in ["@as []", "[]"] {
        assert_eq!(parse_string_list(text), list(&[]));
    }
    assert_eq!(parse_string_list("['a@b', 'c@d']"), list(&["a@b", "c@d"]));
    assert_eq!(parse_string_list("[\"a@b\"]"), list(&["a@b"]));
    assert_eq!(parse_string_list(r"['it\'s']"), list(&["it's"]));
    assert_eq!(parse_string_list(r"['a\\b']"), list(&["a\\b"]));
    assert_eq!(parse_string_list(r#"["a\"b"]"#), list(&["a\"b"]));
    for text in ["a", "['a'", "['a' 'b']", "", "['a',]", "[] trailing", r"['a\q']"] {
        assert_eq!(parse_string_list(text), None, "{text}");
    }
    assert_eq!(format_string_list(&list(&["a", "b"]).unwrap()), "['a', 'b']");
    assert_eq!(format_string_list(&[]), "[]");
    for items in [&[][..], &["a", "b"], &["it's", "a\"b", "a\\b", "\\'"]] {
        assert_eq!(parse_string_list(&format_string_list(&list(items).unwrap())), list(items));
    }
}

/// `execFile`: stdin is an open pipe, stderr has the same limit as stdout, and a program that ends well after the time limit is good.
#[test]
fn the_real_runner_gives_a_settings_program_the_streams_and_limits_of_exec_file() {
    let temporary = tempfile::tempdir().unwrap();
    let program = text(temporary.path().join("gsettings"));
    write_program(&program, "#!/bin/sh\n[ -c /dev/stdin ] && exit 4\neval \"$4\"\necho \"['$1 $2']\"\nexit $3\n");
    let run = |args: &[&str]| {
        let settings = |name: &str, _: &[&str], options: &RunOptions| {
            assert_eq!((name, options.timeout), ("gsettings", Some(Duration::from_secs(5))));
            run_command(&program, args, options)
        };
        enabled_extensions(&settings)
    };
    let much = run(&["one", "two", "0", "printf '%2000000d' 1 >&2"]).unwrap_err();
    assert_eq!(much.message, "stderr maxBuffer length exceeded");
    let late = run(&["one", "two", "0", "echo \"['late']\"; trap 'kill $!; exit 0' TERM; sleep 60 & wait"]);
    assert_eq!(late.unwrap(), Some(vec!["late".into()]));
    assert_eq!(run(&["it's", "a b", "0"]).unwrap(), None);
    assert_eq!(run(&["one", "a b", "0"]).unwrap(), Some(vec!["one a b".into()]));
    assert_eq!(run(&["one", "two", "3"]).unwrap_err().exit_code, Some(3));
    assert!(enabled_extensions(&|_, args, options| run_command("/nonexistent/gsettings", args, options)).is_err());
}

/// The calls of `gsettings`, which answers a `get` with this text. A call whose first word is `failure` fails.
fn with_settings(stdout: &str, failure: &str, change: fn(asb_core::process::Runner) -> bool) -> (bool, Vec<String>) {
    let calls = Mutex::new(Vec::new());
    let result = change(&|program, args, options| {
        assert_eq!((program, options), ("gsettings", &exec_file_options()));
        calls.lock().unwrap().push(args.join(" "));
        if args[0] == failure { Err(RunError::default()) } else { output(stdout) }
    });
    (result, calls.into_inner().unwrap())
}

const GET: &str = "get org.gnome.shell enabled-extensions";

#[test]
fn enable_panel_appends_exactly_one_enabled_uuid_and_never_changes_disabled_extensions() {
    let enable = |stdout: &str, failure| with_settings(stdout, failure, enable_panel);
    let set = format!("set org.gnome.shell enabled-extensions ['other@extension', '{PANEL_UUID}']");
    assert_eq!(enable("['other@extension']", ""), (true, vec![GET.into(), set]));
    assert_eq!(enable(&format!("['{PANEL_UUID}']"), ""), (true, vec![GET.into()]));
    assert_eq!(enable("invalid", ""), (false, vec![GET.into()]));
    assert!(!enable("[]", "get").0 && !enable("[]", "set").0);
}

#[test]
fn disable_panel_preserves_other_extensions_and_refuses_malformed_lists_and_failed_writes() {
    let disable = |stdout: &str, failure| with_settings(stdout, failure, disable_panel);
    let set = "set org.gnome.shell enabled-extensions ['one', 'two']";
    let list = format!("['one', '{PANEL_UUID}', 'two']");
    assert_eq!(disable(&list, ""), (true, vec![GET.into(), set.into()]));
    assert_eq!(disable("['one']", ""), (true, vec![GET.into()]));
    assert!(!disable("invalid", "").0 && !disable(&list, "set").0);
}
