//! The ASB folders and the program search (port of `src/platform-paths.mjs`).
//! Linux values stay as before: a relative XDG value is used as it is.
//! Each branch uses its own path rules, so tests can check both systems on either one.

use std::fs;
use std::io;

use indexmap::IndexSet;

use crate::path::{self, posix, win32};
use crate::platform::{Env, Platform, env_text};
use crate::process::error_code;
use crate::runtime_text::{SystemCall as _, uninterrupted};

fn windows_base(env: &Env, name: &str, home: &str, fallback: &str) -> String {
    match env.get(name) {
        Some(folder) if win32::is_absolute(folder) => folder.clone(),
        _ => win32::join(&[home, "AppData", fallback]),
    }
}

/// A value of an XDG variable that is an absolute path.
fn absolute<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    env.get(name).map(String::as_str).filter(|value| posix::is_absolute(value))
}

/// `value || fallback`
fn or(value: &str, fallback: String) -> String {
    if value.is_empty() { fallback } else { value.to_owned() }
}

pub fn config_dir(env: &Env, platform: Platform, home: &str) -> String {
    if platform.is_windows() {
        return win32::join(&[&windows_base(env, "APPDATA", home, "Roaming"), "asb"]);
    }
    let base = or(env_text(env, "XDG_CONFIG_HOME"), posix::join(&[home, ".config"]));
    posix::join(&[&base, "asb"])
}

pub fn state_dir(env: &Env, platform: Platform, home: &str) -> String {
    if platform.is_windows() {
        return win32::join(&[&windows_base(env, "LOCALAPPDATA", home, "Local"), "asb", "state"]);
    }
    let base = or(env_text(env, "XDG_STATE_HOME"), posix::join(&[home, ".local", "state"]));
    posix::join(&[&base, "asb"])
}

/// The folder of ASB's own live session records of one app (`agy`, `pi`).
pub fn records_dir(name: &str, env: &Env, home: &str, platform: Platform) -> String {
    let state = state_dir(env, platform, home);
    if platform.is_windows() { win32::join(&[&state, name]) } else { path::join(&[&state, name]) }
}

/// The Bridge state folder of the Pi sidecar: Windows keeps it in ASB's own state folder, so the user profile gets no `.local`.
pub fn pi_bridge_state_dir(env: &Env, home: &str, platform: Platform) -> String {
    if platform.is_windows() {
        return win32::join(&[&state_dir(env, platform, home), "asb-bridge", "pi"]);
    }
    posix::join(&[home, ".local", "state", "asb-bridge", "pi"])
}

/// Linux uses an absolute XDG_RUNTIME_DIR. Without it, asb/run in an absolute XDG_STATE_HOME, else in <home>/.local/state
/// (the same rule as ASB Bridge). `state_dir` keeps the old rule for the logs.
pub fn runtime_dir(env: &Env, platform: Platform, home: &str) -> String {
    if platform.is_windows() {
        return win32::join(&[&windows_base(env, "LOCALAPPDATA", home, "Local"), "asb", "run"]);
    }
    if let Some(runtime) = absolute(env, "XDG_RUNTIME_DIR") {
        return posix::join(&[runtime, "asb"]);
    }
    let state = absolute(env, "XDG_STATE_HOME").map_or_else(|| posix::join(&[home, ".local", "state"]), str::to_owned);
    posix::join(&[&state, "asb", "run"])
}

/// The cache folder: the rule of the board launcher on Linux, where only an absolute XDG_CACHE_HOME counts.
pub fn cache_dir(env: &Env, platform: Platform, home: &str) -> String {
    if platform.is_windows() {
        return win32::join(&[&windows_base(env, "LOCALAPPDATA", home, "Local"), "asb", "cache"]);
    }
    let base = absolute(env, "XDG_CACHE_HOME").map_or_else(|| posix::join(&[home, ".cache"]), str::to_owned);
    posix::join(&[&base, "asb"])
}

/// `~` and a leading `~/` (or `~\`) as the home folder.
pub fn expand_home(value: &str, home: &str) -> String {
    if value == "~" {
        return home.to_owned();
    }
    match value.strip_prefix("~/").or_else(|| value.strip_prefix("~\\")) {
        Some(rest) => path::join(&[home, rest]),
        None => value.to_owned(),
    }
}

/// A regular file; other systems than Windows also need the execute bit.
pub fn executable_file(file: &str, platform: Platform) -> io::Result<bool> {
    check_executable(file, platform, false)
}

fn check_executable(file: &str, platform: Platform, app_alias: bool) -> io::Result<bool> {
    #[cfg(unix)]
    let access = {
        use rustix::fs::Access;
        rustix::fs::access(file, if platform.is_windows() { Access::EXISTS } else { Access::EXEC_OK })
            .map_err(io::Error::from)
    };
    // `access` of Windows does not follow a link.
    #[cfg(not(unix))]
    let access = uninterrupted(|| fs::symlink_metadata(file)).map(drop);
    // As `stat` of Node.js: for an app execution alias, `fs::metadata` gives the alias itself and no error.
    #[cfg(windows)]
    let stat = || crate::data_cache::windows::open_attributes(file.as_ref())?.metadata();
    #[cfg(not(windows))]
    let stat = || uninterrupted(|| fs::metadata(file));
    let call = if access.is_err() { "access" } else { "stat" };
    match access.and_then(|()| stat()).map(|info| info.is_file()) {
        // Not by the kind of the error: it is the same for EPERM, which ends the search, and not ENOENT for a name that Windows does not accept.
        Err(error) if error_code(&error) == "EACCES" => {
            // An app execution alias is a link that stat cannot open, but Windows starts it.
            Ok(app_alias
                && platform.is_windows()
                && uninterrupted(|| fs::symlink_metadata(file)).is_ok_and(|info| is_link(&info)))
        }
        Err(error) if matches!(error_code(&error).as_str(), "ENOENT" | "ENOTDIR") => Ok(false),
        result => result.with_path(call, file),
    }
}

#[cfg(not(windows))]
fn is_link(info: &fs::Metadata) -> bool {
    info.is_symlink()
}

/// std does not count an app execution alias as a link: check FILE_ATTRIBUTE_REPARSE_POINT.
#[cfg(windows)]
fn is_link(info: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    info.file_attributes() & 0x400 != 0
}

/// The PATH of an environment. On Windows a copy of the process environment keeps the case of the system (`Path`).
pub fn env_path(env: &Env, platform: Platform) -> &str {
    if platform.is_windows() {
        return env.iter().find(|(name, _)| name.to_uppercase() == "PATH").map_or("", |(_, value)| value);
    }
    env_text(env, "PATH")
}

/// The PATH search of a shell, with the file it found. The baseline reads `process.cwd()` before the search, so in a start folder that is gone it is an
/// error also when each folder of `PATH` is absolute.
pub fn find_executable(name: &str, platform: Platform, env: &Env) -> io::Result<Option<String>> {
    let path_ext = env_text(env, "PATHEXT");
    find_executable_in(name, platform, path_ext, env_path(env, platform), &path::current_dir()?)
}

/// `find_executable` with another search path. Windows splits it with `;` and tries each extension of `path_ext` (empty: the
/// usual ones); other systems need the execute bit.
pub fn find_executable_in(
    name: &str,
    platform: Platform,
    path_ext: &str,
    search_path: &str,
    cwd: &str,
) -> io::Result<Option<String>> {
    let windows = platform.is_windows();
    let names: Vec<String> = if windows {
        let extensions = if path_ext.is_empty() { ".COM;.EXE;.BAT;.CMD" } else { path_ext };
        extensions
            .split(';')
            .filter(|extension| !extension.is_empty())
            .map(|extension| format!("{name}{}", extension.to_lowercase()))
            .collect()
    } else {
        vec![name.to_owned()]
    };
    for directory in search_path.split(if windows { ';' } else { path::DELIMITER }) {
        for candidate in &names {
            let file = path::resolve(cwd, &[directory, candidate]);
            // Windows Terminal installs wt.exe only as an app execution alias. Other aliases, such as the Store stub of python3.exe, do not count.
            if check_executable(&file, platform, windows && name == "wt")? {
                return Ok(Some(file));
            }
        }
    }
    Ok(None)
}

/// The folders where the Bun installer puts bun: <BUN_INSTALL>/bin, then <home>/.bun/bin (Windows: USERPROFILE, else HOME).
/// Only an absolute path counts. The engine can start with a shorter PATH than the user shell (HKCU Run at sign-in, a systemd
/// user service), and the installer adds this folder to the user PATH only.
pub fn bun_folders(platform: Platform, env: &Env) -> Vec<String> {
    let windows = platform.is_windows();
    let join = if windows { win32::join } else { posix::join };
    let is_absolute = if windows { win32::is_absolute } else { posix::is_absolute };
    let home = env_text(env, if windows { "USERPROFILE" } else { "HOME" });
    let home_root = if home.is_empty() { String::new() } else { join(&[home, ".bun"]) };
    let folders: IndexSet<String> = [env_text(env, "BUN_INSTALL"), home_root.as_str()]
        .into_iter()
        .filter(|root| is_absolute(root))
        .map(|root| join(&[root, "bin"]))
        .collect();
    folders.into_iter().collect()
}

/// ASB cannot start a `.cmd` file (for example the npm shim of Bun) without a shell, so on Windows only `bun.exe` counts.
pub fn bun_on_path(platform: Platform, env: &Env) -> io::Result<Option<String>> {
    let path_ext = if platform.is_windows() { ".EXE" } else { "" };
    find_executable_in("bun", platform, path_ext, env_path(env, platform), &path::current_dir()?)
}

/// The Bun file for the engine: PATH first, then the folders of `bun_folders`. `check` tells if a file can run
/// (`executable_file` outside tests).
pub fn find_bun(
    platform: Platform,
    env: &Env,
    check: impl Fn(&str, Platform) -> io::Result<bool>,
) -> io::Result<Option<String>> {
    if let Some(file) = bun_on_path(platform, env)? {
        return Ok(Some(file));
    }
    for folder in bun_folders(platform, env) {
        let file =
            if platform.is_windows() { win32::join(&[&folder, "bun.exe"]) } else { posix::join(&[&folder, "bun"]) };
        if check(&file, platform)? {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

/// The text for "no Bun": it names the folders that `find_bun` tried after PATH.
pub fn bun_not_found(folders: &[String]) -> String {
    let places = if folders.is_empty() { String::new() } else { format!(" or in {}", folders.join(" or ")) };
    format!("Bun was not found on PATH{places}.")
}

/// Codex on Windows saves verbatim paths (`\\?\C:\x`, `\\?\UNC\server\share`).
pub fn strip_windows_verbatim_path(cwd: &str) -> String {
    if let Some(share) = cwd.strip_prefix("\\\\?\\UNC\\") {
        return format!("\\\\{share}");
    }
    match cwd.strip_prefix("\\\\?\\") {
        Some(rest) if matches!(rest.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()) => {
            rest.to_owned()
        }
        _ => cwd.to_owned(),
    }
}
