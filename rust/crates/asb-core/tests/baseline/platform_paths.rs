//! `test/platform-paths.test.mjs`. Its tests of other modules go with those modules: the network kinds and the certificate script
//! (phone-gateway), the Claude app folder (claude-data), the session link (session-opener), the launcher (app-sources), the Run value
//! (asb-engine), and the firewall rule (asb-setup).

use std::fs;

use asb_core::platform::Platform::{Linux, Windows};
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

#[cfg(unix)]
fn set_mode(file: &str, mode: u32) {
    asb_core::safe_file::set_mode(file, mode).unwrap();
}

#[cfg(unix)]
#[test]
fn the_path_lookup_takes_only_a_regular_file_that_can_run() {
    let dir = tempfile::tempdir().unwrap();
    let folders = ["a", "b", "c"].map(|name| at(&dir, name));
    let [folder, text, program] = folders.each_ref().map(|folder| at(folder, "codex"));
    fs::create_dir_all(&folder).unwrap();
    for (file, mode) in [(&text, 0o644), (&program, 0o755)] {
        fs::create_dir(asb_core::path::dirname(file)).unwrap();
        fs::write(file, "#!/bin/sh\n").unwrap();
        set_mode(file, mode);
    }
    let env = env(&[("PATH", &folders.join(":"))]);
    assert_eq!(find_executable("codex", Linux, &env).unwrap(), Some(program.clone()));
    fs::remove_file(program).unwrap();
    assert_eq!(find_executable("codex", Linux, &env).unwrap(), None);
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
    assert_eq!(find("opencode", Some(".EXE;.CMD")), None);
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
    let codex = at(&bin, "codex");
    fs::write(&codex, "").unwrap();
    set_mode(&codex, 0o755);
    let env = env(&[("PATH", &bin)]);
    assert_eq!(find_executable("codex", Linux, &env).unwrap(), Some(codex));
}
