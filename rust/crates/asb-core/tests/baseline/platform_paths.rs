//! `test/platform-paths.test.mjs`. Its tests of other modules go with those modules: the network kinds and the certificate script
//! (phone-gateway), the Claude app folder (claude-data), the session link (session-opener), the launcher (app-sources), the Run value
//! (asb-engine), and the firewall rule (asb-setup).

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;

use asb_core::platform::Platform::{self, Linux, Windows};
use asb_core::platform_paths::*;

use crate::support::{at, env};

#[test]
fn the_asb_folders_keep_the_linux_values_and_use_appdata_and_localappdata_on_windows() {
    let home = "/home/test";
    for (values, config, state, runtime) in [
        (vec![], "/home/test/.config/asb", "/home/test/.local/state/asb", "/home/test/.local/state/asb/run"),
        (
            vec![("XDG_CONFIG_HOME", "/config"), ("XDG_STATE_HOME", "/state"), ("XDG_RUNTIME_DIR", "/run/user/1000")],
            "/config/asb",
            "/state/asb",
            "/run/user/1000/asb",
        ),
        (
            vec![
                ("XDG_CONFIG_HOME", "relative"),
                ("XDG_STATE_HOME", "relative-state"),
                ("XDG_RUNTIME_DIR", "relative-run"),
            ],
            "relative/asb",
            "relative-state/asb",
            "/home/test/.local/state/asb/run",
        ),
    ] {
        let env = env(&values);
        assert_eq!(config_dir(&env, Linux, home), config);
        assert_eq!(state_dir(&env, Linux, home), state);
        assert_eq!(runtime_dir(&env, Linux, home), runtime);
    }
    let state_only = env(&[("XDG_STATE_HOME", "/state"), ("XDG_RUNTIME_DIR", "")]);
    assert_eq!(runtime_dir(&state_only, Linux, home), "/state/asb/run");
    // A relative XDG_STATE_HOME is not used for the runtime folder (the ASB Bridge rule); state_dir keeps it.
    let relative = env(&[("XDG_STATE_HOME", "relative-state")]);
    assert_eq!(runtime_dir(&relative, Linux, home), "/home/test/.local/state/asb/run");
    assert_eq!(state_dir(&relative, Linux, home), "relative-state/asb");
    let win_home = "C:\\Users\\test";
    let windows = env(&[("APPDATA", "D:\\Roaming"), ("LOCALAPPDATA", "D:\\Local"), ("XDG_CONFIG_HOME", "/ignored")]);
    assert_eq!(config_dir(&windows, Windows, win_home), "D:\\Roaming\\asb");
    assert_eq!(state_dir(&windows, Windows, win_home), "D:\\Local\\asb\\state");
    assert_eq!(runtime_dir(&windows, Windows, win_home), "D:\\Local\\asb\\run");
    for missing in [env(&[]), env(&[("APPDATA", "relative"), ("LOCALAPPDATA", "")])] {
        assert_eq!(config_dir(&missing, Windows, win_home), "C:\\Users\\test\\AppData\\Roaming\\asb");
        assert_eq!(state_dir(&missing, Windows, win_home), "C:\\Users\\test\\AppData\\Local\\asb\\state");
        assert_eq!(runtime_dir(&missing, Windows, win_home), "C:\\Users\\test\\AppData\\Local\\asb\\run");
    }
}

#[test]
fn the_cache_folder_follows_the_board_launcher_on_linux_and_is_in_localappdata_on_windows() {
    let home = "/home/test";
    // Only an absolute XDG_CACHE_HOME counts.
    assert_eq!(cache_dir(&env(&[]), Linux, home), "/home/test/.cache/asb");
    assert_eq!(cache_dir(&env(&[("XDG_CACHE_HOME", "/cache")]), Linux, home), "/cache/asb");
    assert_eq!(cache_dir(&env(&[("XDG_CACHE_HOME", "relative-cache")]), Linux, home), "/home/test/.cache/asb");
    let windows = env(&[("LOCALAPPDATA", "D:\\Local"), ("XDG_CACHE_HOME", "/ignored")]);
    assert_eq!(cache_dir(&windows, Windows, "C:\\Users\\test"), "D:\\Local\\asb\\cache");
    let relative = env(&[("LOCALAPPDATA", "relative")]);
    assert_eq!(cache_dir(&relative, Windows, "C:\\Users\\test"), "C:\\Users\\test\\AppData\\Local\\asb\\cache");
}

#[test]
fn the_bun_folders_are_bun_install_bin_then_the_user_bun_bin_and_only_an_absolute_path_counts() {
    let folders = |platform, values: &[(&str, &str)]| bun_folders(platform, &env(values));
    assert_eq!(folders(Linux, &[("HOME", "/home/a")]), ["/home/a/.bun/bin"]);
    let both = folders(Linux, &[("HOME", "/home/a"), ("BUN_INSTALL", "/opt/bun")]);
    assert_eq!(both, ["/opt/bun/bin", "/home/a/.bun/bin"]);
    // The Bun installer sets BUN_INSTALL to the default folder: one entry.
    assert_eq!(folders(Linux, &[("HOME", "/home/a"), ("BUN_INSTALL", "/home/a/.bun")]), ["/home/a/.bun/bin"]);
    assert!(folders(Linux, &[("HOME", "relative"), ("BUN_INSTALL", "bun")]).is_empty());
    assert!(folders(Linux, &[("HOME", ""), ("BUN_INSTALL", "")]).is_empty());
    assert!(folders(Linux, &[("USERPROFILE", "C:\\Users\\a")]).is_empty());
    assert_eq!(folders(Windows, &[("USERPROFILE", "C:\\Users\\a")]), ["C:\\Users\\a\\.bun\\bin"]);
    let both = folders(Windows, &[("USERPROFILE", "C:\\Users\\a"), ("BUN_INSTALL", "D:\\tools\\bun")]);
    assert_eq!(both, ["D:\\tools\\bun\\bin", "C:\\Users\\a\\.bun\\bin"]);
    assert!(folders(Windows, &[("HOME", "/home/a"), ("BUN_INSTALL", "bun")]).is_empty());
    assert_eq!(bun_not_found(&[]), "Bun was not found on PATH.");
    let folders = ["/a/bin".to_owned(), "/b/bin".to_owned()];
    assert_eq!(bun_not_found(&folders), "Bun was not found on PATH or in /a/bin or /b/bin.");
}

// A PATH folder that does not exist, so that only the standard folders can give a Bun.
const NO_PATH: &str = "/tmp/asb-no-bun-folder";
const USER_BUN: &str = "C:\\Users\\a\\.bun\\bin\\bun.exe";
const INSTALL_BUN: &str = "D:\\tools\\bun\\bin\\bun.exe";

#[test]
fn on_windows_the_bun_lookup_tries_bun_exe_in_bun_install_then_in_userprofile_with_the_file_check_of_the_caller() {
    let files = RefCell::new(HashSet::from([INSTALL_BUN, USER_BUN]));
    let seen = RefCell::new(Vec::new());
    let find = |platform, values: &[(&str, &str)]| {
        let check = |file: &str, platform: Platform| {
            seen.borrow_mut().push((file.to_owned(), platform));
            Ok(files.borrow().contains(file))
        };
        find_bun(platform, &env(values), check).unwrap()
    };
    let values = [("PATH", NO_PATH), ("USERPROFILE", "C:\\Users\\a"), ("BUN_INSTALL", "D:\\tools\\bun")];
    assert_eq!(find(Windows, &values).as_deref(), Some(INSTALL_BUN));
    assert_eq!(seen.take(), [(INSTALL_BUN.to_owned(), Windows)]);
    files.borrow_mut().remove(INSTALL_BUN);
    assert_eq!(find(Windows, &values).as_deref(), Some(USER_BUN));
    files.borrow_mut().clear();
    assert_eq!(find(Windows, &values), None);
    // A relative BUN_INSTALL and a missing USERPROFILE give no candidate at all.
    seen.take();
    assert_eq!(find(Windows, &[("PATH", NO_PATH), ("BUN_INSTALL", "bun")]), None);
    assert!(seen.take().is_empty());
    let home_bun = "/home/a/.bun/bin/bun";
    files.borrow_mut().insert(home_bun);
    assert_eq!(find(Linux, &[("PATH", NO_PATH), ("HOME", "/home/a")]).as_deref(), Some(home_bun));
    assert_eq!(seen.take(), [(home_bun.to_owned(), Linux)]);
}

/// npm puts only its shim bun.cmd on PATH, and ASB cannot start a .cmd file without a shell. Three baseline tests, one for each row.
#[test]
fn on_windows_the_bun_lookup_does_not_take_a_bun_cmd_on_path() {
    for (files, standard, on_path) in
        [(&["bun.cmd"][..], false, false), (&["bun.cmd"], true, false), (&["bun.cmd", "bun.exe"], false, true)]
    {
        let folder = tempfile::tempdir().unwrap();
        for file in files {
            fs::write(folder.path().join(file), "").unwrap();
        }
        let env = env(&[
            ("PATH", folder.path().to_str().unwrap()),
            ("PATHEXT", ".COM;.EXE;.BAT;.CMD"),
            ("USERPROFILE", "C:\\Users\\a"),
        ]);
        let found = find_bun(Windows, &env, |file, _| Ok(standard && file == USER_BUN)).unwrap();
        let expected = match (on_path, standard) {
            (true, _) => Some(at(&folder, "bun.exe")),
            (_, true) => Some(USER_BUN.to_owned()),
            _ => None,
        };
        assert_eq!(found, expected, "{files:?} {standard}");
    }
}

#[cfg(unix)]
fn set_mode(file: &str, mode: u32) {
    asb_core::safe_file::set_mode(file, mode).unwrap();
}

#[cfg(unix)]
#[test]
fn the_bun_lookup_takes_path_first_then_bun_install_then_home_and_only_a_regular_file_that_can_run_counts() {
    let dir = tempfile::tempdir().unwrap();
    let bun = |folder: &str, mode| {
        fs::create_dir_all(folder).unwrap();
        let file = at(folder, "bun");
        fs::write(&file, "#!/bin/sh\n").unwrap();
        set_mode(&file, mode);
        file
    };
    let (path_folder, install_folder, home) = (at(&dir, "bin"), at(&dir, "install"), at(&dir, "home"));
    let env = env(&[("PATH", &path_folder), ("BUN_INSTALL", &install_folder), ("HOME", &home)]);
    let find = || find_bun(Linux, &env, executable_file).unwrap();
    assert_eq!(find(), None);
    let standard = bun(&at(&home, ".bun/bin"), 0o644);
    // A file without the execute bit does not count, and neither does a folder named bun.
    assert_eq!(find(), None);
    set_mode(&standard, 0o755);
    assert_eq!(find(), Some(standard.clone()));
    let install = bun(&at(&install_folder, "bin"), 0o755);
    assert_eq!(find(), Some(install.clone()));
    fs::remove_file(&install).unwrap();
    fs::create_dir(&install).unwrap();
    assert_eq!(find(), Some(standard));
    let on_path = bun(&path_folder, 0o755);
    assert_eq!(find(), Some(on_path));
}

#[test]
fn on_windows_the_path_lookup_also_reads_the_path_key_of_a_plain_copy_of_process_env() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("pi.cmd"), "").unwrap();
    let env = env(&[("Path", dir.path().to_str().unwrap()), ("PATHEXT", ".CMD")]);
    assert_eq!(find_executable("pi", Windows, &env).unwrap(), Some(at(&dir, "pi.cmd")));
    assert_eq!(find_executable("pi", Linux, &env).unwrap(), None);
}

/// `bridge-windows.test.mjs` 19
#[test]
fn the_windows_path_search_splits_path_and_tries_each_extension_in_each_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = (at(&dir, "a"), at(&dir, "b"));
    // A folder with the name of a program and a file without an extension do not count.
    fs::create_dir_all(at(&first, "codex.exe")).unwrap();
    fs::write(at(&first, "codex"), "").unwrap();
    fs::create_dir(&second).unwrap();
    fs::write(at(&second, "codex.cmd"), "").unwrap();
    let folders = format!("{first};{second}");
    let find = |name: &str, extensions: Option<&str>| {
        let mut values = vec![("PATH", &*folders)];
        values.extend(extensions.map(|extensions| ("PATHEXT", extensions)));
        find_executable(name, Windows, &env(&values)).unwrap()
    };
    assert_eq!(find("codex", Some(".EXE;.CMD")), Some(at(&second, "codex.cmd")));
    assert_eq!(find("codex", Some(".BAT")), None);
    assert_eq!(find("bun", Some(".EXE;.CMD")), None);
    // The usual extensions start with .COM.
    fs::write(at(&second, "codex.com"), "").unwrap();
    assert_eq!(find("codex", None), Some(at(&second, "codex.com")));
}

#[cfg(unix)]
#[test]
fn on_windows_the_app_execution_alias_of_windows_terminal_counts_as_a_program_and_no_other_alias_does() {
    if rustix::process::getuid().is_root() {
        return;
    }
    // A link into a folder without access gives the same EACCES from stat as a WindowsApps alias.
    let dir = tempfile::tempdir().unwrap();
    let locked = at(&dir, "locked");
    fs::create_dir(&locked).unwrap();
    for name in ["wt.exe", "python3.exe"] {
        fs::write(at(&locked, name), "").unwrap();
        std::os::unix::fs::symlink(at(&locked, name), at(&dir, name)).unwrap();
    }
    set_mode(&locked, 0);
    let folder = dir.path().to_str().unwrap();
    let windows = env(&[("Path", folder), ("PATHEXT", ".EXE")]);
    let wt = find_executable("wt", Windows, &windows);
    // The Store stub of python3.exe is also an alias, but it does not run Python.
    let python = find_executable("python3", Windows, &windows);
    let linux = find_executable("wt", Linux, &env(&[("PATH", folder)]));
    set_mode(&locked, 0o700);
    assert_eq!(wt.unwrap(), Some(at(&dir, "wt.exe")));
    assert_eq!(python.unwrap(), None);
    assert_eq!(linux.unwrap(), None);
}

/// No baseline test: the values are from Node.js.
#[test]
fn home_paths_and_the_folders_of_agy_and_pi() {
    let home_y = asb_core::path::join(&["/home/a", "y"]);
    let home_x = asb_core::path::join(&["/home/a", "x"]);
    for (value, expected) in [
        ("~", "/home/a"),
        ("~/x/../y", home_y.as_str()),
        ("~\\x", home_x.as_str()),
        ("~b", "~b"),
        ("/x", "/x"),
        ("", ""),
    ] {
        assert_eq!(expand_home(value, "/home/a"), expected);
    }
    let windows = env(&[("LOCALAPPDATA", "D:\\Local")]);
    let agy = asb_core::path::join(&["/home/a", ".local", "state", "asb", "agy"]);
    assert_eq!(records_dir("agy", &env(&[]), "/home/a", Linux), agy);
    assert_eq!(records_dir("pi", &windows, "C:\\Users\\a", Windows), "D:\\Local\\asb\\state\\pi");
    assert_eq!(pi_bridge_state_dir(&env(&[]), "/home/a", Linux), "/home/a/.local/state/asb-bridge/pi");
    let state = env(&[("XDG_STATE_HOME", "/state")]);
    assert_eq!(pi_bridge_state_dir(&state, "/home/a", Linux), "/home/a/.local/state/asb-bridge/pi");
    let profile = "C:\\Users\\a\\AppData\\Local\\asb\\state\\asb-bridge\\pi";
    assert_eq!(pi_bridge_state_dir(&env(&[]), "C:\\Users\\a", Windows), profile);
    assert_eq!(pi_bridge_state_dir(&windows, "C:\\Users\\a", Windows), "D:\\Local\\asb\\state\\asb-bridge\\pi");
}

/// No baseline test: an error that is not about access or a missing file goes to the caller.
#[cfg(unix)]
#[test]
fn a_link_loop_on_the_path_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(at(&dir, "tool"), at(&dir, "tool")).unwrap();
    let result = find_executable("tool", Linux, &env(&[("PATH", dir.path().to_str().unwrap())]));
    // The code of Node.js for the same link.
    assert_eq!(asb_core::process::error_code(&result.unwrap_err()), "ELOOP");
}

/// The result of `os.homedir()` with these values: an empty HOME counts, and the ASB folders are then relative.
#[cfg(unix)]
#[test]
fn an_empty_home_is_the_home_folder() {
    let name = "platform_paths::an_empty_home_is_the_home_folder";
    for home in ["", "/made-up"] {
        if crate::support::in_own_process(name, &[("HOME", home)]).is_some() && std::env::var("HOME").unwrap() == home {
            assert_eq!(asb_core::platform::home_dir().unwrap(), home);
        }
    }
}

/// No baseline test: Node.js passes over EACCES, and EPERM ends the search. A container or a protected folder can give it.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn a_file_that_the_system_does_not_let_asb_look_at_ends_the_search() {
    use rustix::io::Errno;

    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "tool");
    fs::write(&file, "").unwrap();
    set_mode(&file, 0o755);
    let env = env(&[("PATH", dir.path().to_str().unwrap())]);
    let find = |errno| crate::support::with_refused_call("access", errno, || find_executable("tool", Linux, &env));
    assert_eq!(find_executable("tool", Linux, &env).unwrap(), Some(file));
    assert_eq!(find(Errno::ACCESS).unwrap(), None);
    assert_eq!(asb_core::process::error_code(&find(Errno::PERM).unwrap_err()), "EPERM");
}

/// `os.homedir()` throws for a user with no HOME and no account record, and for a HOME that is too long.
#[cfg(unix)]
#[test]
fn a_user_with_no_home_folder_is_an_error() {
    use asb_core::platform::home_dir;

    let name = "platform_paths::a_user_with_no_home_folder_is_an_error";
    let longest = if cfg!(target_os = "macos") { 1023 } else { 4095 };
    for length in [longest, longest + 1] {
        let home = "/".repeat(length);
        if crate::support::in_own_process(name, &[("HOME", &home)]).is_none() || std::env::var_os("HOME").is_none() {
            continue;
        }
        if std::env::var("HOME").unwrap() == home {
            let coded = |error: std::io::Error| (asb_core::process::error_code(&error), error.to_string());
            let result = home_dir().map_err(coded);
            let error = "A system error occurred: uv_os_homedir returned ENOBUFS (no buffer space available)";
            assert_eq!(
                result,
                if length == longest { Ok(home) } else { Err(("ERR_SYSTEM_ERROR".into(), error.into())) }
            );
        }
    }
    if std::env::var_os("ASB_TEST_OWN_PROCESS").is_some() {
        if std::env::var_os("HOME").is_none() {
            let error = home_dir().unwrap_err().to_string();
            let expected = "A system error occurred: uv_os_homedir returned ENOENT (no such file or directory)";
            assert_eq!(error, expected);
            assert!(asb_core::linux_system::board_check_file(&env(&[("XDG_CACHE_HOME", "/k")]), Linux).is_err());
            asb_core::program::start(asb_core::platform::Runtime::Bun);
            assert_eq!(home_dir().unwrap_err().to_string(), "ENOENT: no such file or directory, uv_os_homedir");
        }
        return;
    }
    // A user number with no account. Some systems do not allow this.
    let mut command = std::process::Command::new("unshare");
    command.args(["--user", "--map-user=54321"]).arg(std::env::current_exe().unwrap()).args(["--exact", name]);
    command.env_remove("HOME").env("ASB_TEST_OWN_PROCESS", "1");
    let Ok(output) = crate::support::output_of(&mut command) else { return };
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!text.contains("running 1 test") || output.status.success(), "{text}");
}

/// `getpwuid_r` needs a larger buffer for this record. The first folder is the longest one that Node.js takes. Bun takes each one.
#[cfg(target_os = "linux")]
#[test]
fn a_long_account_record_gives_its_home_folder() {
    let name = "platform_paths::a_long_account_record_gives_its_home_folder";
    for (size, runtime) in [(4095, "node"), (4096, "node"), (4096, "bun"), (5001, "bun")] {
        let dir = tempfile::tempdir().unwrap();
        let (file, home) = (at(&dir, "passwd"), format!("/{}", "h".repeat(size - 1)));
        fs::write(&file, format!("root:x:0:0:{}:{home}:/bin/sh\n", "x".repeat(3000))).unwrap();
        let setup = "mount --bind \"$ASB_TEST_PASSWD\" /etc/passwd && unset HOME";
        let variables = [("ASB_TEST_PASSWD", file.as_str()), ("ASB_TEST_RUNTIME", runtime)];
        if crate::support::in_own_namespace(name, setup, &variables).is_none() {
            continue;
        }
        let text = fs::read_to_string("/etc/passwd").unwrap();
        let home = text.split(':').nth(5).unwrap();
        let in_bun = std::env::var("ASB_TEST_RUNTIME").unwrap() == "bun";
        if in_bun {
            asb_core::program::start(asb_core::platform::Runtime::Bun);
        }
        let expected =
            if in_bun || home.len() < 4096 { Ok(home.to_owned()) } else { Err("ERR_SYSTEM_ERROR".to_owned()) };
        assert_eq!(asb_core::platform::home_dir().map_err(|error| asb_core::process::error_code(&error)), expected);
        return;
    }
}

/// The user that counts is the effective one, as in libuv. Here the system says that the real one is root.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
#[allow(unsafe_code)]
fn the_home_folder_is_the_one_of_the_effective_user() {
    use asb_core::platform::home_dir;
    if crate::support::in_own_process("platform_paths::the_home_folder_is_the_one_of_the_effective_user", &[]).is_none()
    {
        return;
    }
    // Nothing else reads the environment in this process: it has only this test.
    unsafe { std::env::remove_var("HOME") };
    let own = home_dir().unwrap();
    let as_root = crate::support::with_call_result("getuid", 0, || {
        assert!(rustix::process::getuid().is_root());
        home_dir().unwrap()
    });
    assert_eq!(as_root, own);
}

/// The rule of `process.env`, also for the programs that ASB starts. dash takes the last value of a name. Bun has the last value and the first home
/// folder.
#[cfg(unix)]
#[test]
#[allow(unsafe_code)]
fn the_first_value_of_a_repeated_variable_counts() {
    use asb_core::platform::{Runtime, current_env, home_dir};
    use asb_core::process::{RunOptions, run_command};
    use std::ffi::{CString, c_char};

    unsafe extern "C" {
        static mut environ: *const *const c_char;
    }
    let name = "platform_paths::the_first_value_of_a_repeated_variable_counts";
    let own = |bun| crate::support::in_own_process(name, &[("ASB_TEST_BUN", bun)]);
    if own("").is_none() {
        own("1");
        return;
    }
    let bun = std::env::var("ASB_TEST_BUN").unwrap() == "1";
    if bun {
        asb_core::program::start(Runtime::Bun);
    }
    let texts = [
        "HOME=/first",
        "XDG_CACHE_HOME=/k1",
        "HOME=/second",
        "XDG_CACHE_HOME=/k2",
        if bun { "PATH=/none" } else { "PATH=/usr/bin:/bin" },
        if bun { "PATH=/usr/bin:/bin" } else { "PATH=/none" },
        "B=",
    ];
    let texts = texts.map(|text| CString::new(text).unwrap());
    let mut pointers: Vec<_> = texts.iter().map(|text| text.as_ptr()).collect();
    pointers.push(std::ptr::null());
    // std cannot make such an environment. Nothing else runs in this process, and the texts live until its end.
    unsafe { environ = pointers.leak().as_ptr() };
    std::mem::forget(texts);
    let (home, cache) = if bun { ("/second", "/k2") } else { ("/first", "/k1") };
    let expected = env(&[("HOME", home), ("XDG_CACHE_HOME", cache), ("PATH", "/usr/bin:/bin"), ("B", "")]);
    assert_eq!(current_env().iter().collect::<Vec<_>>(), expected.iter().collect::<Vec<_>>());
    assert_eq!(home_dir().unwrap(), "/first");
    assert_eq!(cache_dir(&current_env(), Linux, "/first"), format!("{cache}/asb"));
    let output = run_command("sh", &["-c", "echo $HOME $XDG_CACHE_HOME; exec env"], &RunOptions::default()).unwrap();
    let lines: Vec<_> = output.stdout.lines().filter(|line| line.contains("HOME") || line.starts_with('/')).collect();
    assert_eq!(lines[0], format!("{home} {cache}"));
    let other = if bun { "first" } else { "second" };
    assert!(!output.stdout.contains(other) && !output.stdout.contains("/none"), "{lines:?}");
}

/// The results of the baseline in Node.js and Bun, except for a relative folder in Bun (D-40).
#[cfg(unix)]
#[test]
fn a_start_folder_that_is_gone_is_an_error_only_for_a_call_that_needs_it() {
    use asb_core::mcode::live::mcode_data_dir;
    use asb_core::path::{resolve_dir, resolve_here};
    use asb_core::pi::{pi_agent_dir, pi_sessions_dir};

    const TEST: &str = "platform_paths::a_start_folder_that_is_gone_is_an_error_only_for_a_call_that_needs_it";
    if crate::support::in_own_process(TEST, &[]).is_none() {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    std::env::set_current_dir(&folder).unwrap();
    drop(folder);
    let gone = |result: std::io::Result<String>| {
        let error = result.unwrap_err();
        assert_eq!(asb_core::process::error_code(&error), "ENOENT");
        assert!(error.to_string().starts_with("ENOENT: process.cwd failed with error no such file"), "{error}");
    };
    gone(resolve_dir());
    gone(resolve_here("a"));
    assert_eq!(resolve_here("/a/../b").unwrap(), "/b");
    let (absolute, relative) = (env(&[("PI_CODING_AGENT_DIR", "/a/../b")]), env(&[("PI_CODING_AGENT_DIR", "b")]));
    assert_eq!(pi_agent_dir(&absolute, "/h").unwrap(), "/b");
    assert_eq!(pi_sessions_dir(&absolute, "/h").unwrap(), "/b/sessions");
    gone(pi_agent_dir(&relative, "/h"));
    gone(pi_sessions_dir(&relative, "/h"));
    let relative = env(&[("PI_CODING_AGENT_SESSION_DIR", "b")]);
    gone(pi_sessions_dir(&relative, "/h"));
    for name in ["MINIMAX_DATA_DIR", "MAVIS_DATA_DIR"] {
        assert_eq!(mcode_data_dir(&env(&[(name, "/a/../b")]), "/h").unwrap(), "/b");
        gone(mcode_data_dir(&env(&[(name, "b")]), "/h"));
        gone(mcode_data_dir(&env(&[(name, ".")]), "/h"));
    }
    assert_eq!(mcode_data_dir(&env(&[]), "/h").unwrap(), "/h/.minimax");
    // `findExecutable` reads `process.cwd()` first.
    gone(find_executable("sh", Linux, &env(&[("PATH", "/bin")])).map(Option::unwrap));
}

/// `process.cwd()` keeps its first answer, so an engine whose start folder is gone still finds its programs.
#[cfg(unix)]
#[test]
fn the_process_folder_is_the_one_of_the_first_call() {
    use asb_core::path::current_dir;

    if crate::support::in_own_process("platform_paths::the_process_folder_is_the_one_of_the_first_call", &[]).is_none()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (folder, bin) = (at(dir.path().canonicalize().unwrap(), "start"), at(&dir, "bin"));
    fs::create_dir(&folder).unwrap();
    fs::create_dir(&bin).unwrap();
    std::env::set_current_dir(&folder).unwrap();
    fs::remove_dir(&folder).unwrap();
    // An error is not kept.
    assert!(current_dir().is_err());
    fs::create_dir(&folder).unwrap();
    std::env::set_current_dir(&folder).unwrap();
    assert_eq!(current_dir().unwrap(), folder);
    fs::remove_dir(&folder).unwrap();
    assert_eq!(current_dir().unwrap(), folder);
    let bun = at(&bin, "bun");
    fs::write(&bun, "").unwrap();
    set_mode(&bun, 0o755);
    let env = env(&[("PATH", &bin)]);
    assert_eq!(find_executable("bun", Linux, &env).unwrap(), Some(bun.clone()));
    assert_eq!(find_bun(Linux, &env, executable_file).unwrap(), Some(bun));
}
