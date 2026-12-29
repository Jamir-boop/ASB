//! The tools that ASB needs on Linux (port of `src/linux-system.mjs`). Every PATH search uses `find_executable`.
//! `nodeFacts` has no port: this program is not Node.js, so the caller gives the facts of a Node.js that it found.

use std::fs;
use std::io;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};

use crate::data_cache::mtime_ms;
use crate::js;
use crate::path::{self, posix, win32};
use crate::platform::{Env, Platform, env_text, home_dir};
use crate::platform_paths::{cache_dir, find_executable};
use crate::process::{RunOptions, Runner};
use crate::runtime_text::{read_text, remove_file_sync, uninterrupted};
use crate::safe_file::{create_private_dir, write_atomic};

static WORD_PARTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^(--[A-Za-z-]+=)?(.*)$").expect("a fixed pattern"));

/// A command line for a person: a word with a space or a quote gets single quotes, after its `--name=` part.
pub fn shell_text(words: &[&str]) -> String {
    let quoted = words.iter().map(|word| {
        if !word.contains(|char| js::is_white_space(char) || matches!(char, '\'' | '"')) {
            return (*word).to_owned();
        }
        let parts = WORD_PARTS.captures(word);
        let part = |index| parts.as_ref().and_then(|parts| parts.get(index)).map_or("", |part| part.as_str());
        format!("{}'{}'", part(1), part(2).replace('\'', "'\\''"))
    });
    quoted.collect::<Vec<_>>().join(" ")
}

/// The programs of a default MSYS2 UCRT64 install; it has GTK 4 and Libadwaita for the board.
pub const MSYS2_FOLDER: &str = "C:\\msys64\\ucrt64\\bin";
pub const GTK_FLOOR: [u32; 2] = [4, 14];
pub const ADW_FLOOR: [u32; 2] = [1, 5];

/// True when the version is at least the floor (major, minor).
pub fn at_least([major, minor, _]: [u32; 3], floor: [u32; 2]) -> bool {
    [major, minor] >= floor
}

/// Major and minor.
pub fn short_version([major, minor, _]: [u32; 3]) -> String {
    format!("{major}.{minor}")
}

/// What `asb-tray --probe` prints: one JSON object. A library that is not there is null.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct BoardVersions {
    pub gtk: Option<[u32; 3]>,
    pub adw: Option<[u32; 3]>,
    pub glib: Option<[u32; 3]>,
    /// If the desktop shows tray icons. `None` without an answer of the session bus.
    #[serde(rename = "trayHost")]
    pub tray_host: Option<bool>,
}

/// The board program and the tray program of a package.
pub fn package_program(root: &str, name: &str, platform: Platform) -> String {
    if platform.is_windows() {
        win32::join(&[root, "bin", &format!("{name}.exe")])
    } else {
        posix::join(&[root, "bin", name])
    }
}

/// The folders that can have the GTK of the Windows board. The folder of an absolute ASB_PYTHON is the only one; the user or a package chose it.
/// Else `system`, then the folder of the python on PATH (PATHEXT). On other systems the loader finds GTK by itself.
pub fn library_folders(env: &Env, platform: Platform, system: &str) -> io::Result<Vec<String>> {
    if !platform.is_windows() {
        return Ok(Vec::new());
    }
    let chosen = env_text(env, "ASB_PYTHON");
    if win32::is_absolute(chosen) {
        return Ok(vec![win32::dirname(chosen).to_owned()]);
    }
    let mut folders = Vec::new();
    if fs::metadata(system).is_ok_and(|info| info.is_dir()) {
        folders.push(system.to_owned());
    }
    if let Some(python) = find_executable("python", platform, env)? {
        let folder = win32::dirname(&python).to_owned();
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    Ok(folders)
}

/// The environment with this folder first in PATH, where Windows looks for a DLL. PATH keeps its name (`Path`).
pub fn with_library_folder(env: &Env, folder: Option<&str>) -> Env {
    let mut env = env.clone();
    if let Some(folder) = folder {
        let name = env.keys().find(|name| name.eq_ignore_ascii_case("PATH")).cloned().unwrap_or_else(|| "PATH".into());
        let path = env.get(&name).filter(|path| !path.is_empty()).map(|path| format!("{folder};{path}"));
        env.insert(name, path.unwrap_or_else(|| folder.into()));
    }
    env
}

/// What the check starts: the tray program of this package, and the folders of `library_folders`.
#[derive(Clone, Copy)]
pub struct BoardProbe<'a> {
    pub env: &'a Env,
    pub run: Runner<'a>,
    pub program: &'a str,
    pub folders: &'a [String],
}

impl BoardProbe<'_> {
    /// A program that does not run or prints no JSON object finds no library.
    fn versions(&self, folder: Option<&str>) -> BoardVersions {
        let env = with_library_folder(self.env, folder);
        let options = RunOptions { env: Some(&env), timeout: Some(Duration::from_secs(5)), ..RunOptions::default() };
        let output = (self.run)(self.program, &["--probe"], &options).ok();
        output.and_then(|output| serde_json::from_str(&output.stdout).ok()).unwrap_or_default()
    }
}

/// The result of `boardCheck`. `reason` is empty when the board can run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardCheck {
    pub ok: bool,
    pub versions: BoardVersions,
    pub reason: String,
    /// The folder of `library_folders` that the board needs first in PATH.
    pub folder: Option<String>,
}

fn reason(versions: &BoardVersions) -> String {
    let library = |name: &str, missing: &str, version: Option<[u32; 3]>, floor: [u32; 2]| match version {
        None => Some(format!("{missing} is not installed.")),
        Some(version) if at_least(version, floor) => None,
        Some(version) => Some(format!("{name} {} is older than {}.{}.", short_version(version), floor[0], floor[1])),
    };
    let reasons = [
        library("GTK", "GTK 4", versions.gtk, GTK_FLOOR),
        library("Libadwaita", "Libadwaita", versions.adw, ADW_FLOOR),
    ];
    reasons.into_iter().flatten().collect::<Vec<_>>().join(" ")
}

/// Probes with each folder in order and uses the first with GTK, else the result of the first one.
pub fn board_check(probe: BoardProbe) -> BoardCheck {
    let mut folders = probe.folders.iter().map(|folder| Some(folder.as_str()));
    let first = folders.next().flatten();
    let mut best = (first, probe.versions(first));
    if best.1.gtk.is_none() {
        let next = folders.map(|folder| (folder, probe.versions(folder))).find(|(_, versions)| versions.gtk.is_some());
        best = next.unwrap_or(best);
    }
    let (folder, versions) = best;
    let reason = reason(&versions);
    BoardCheck { ok: reason.is_empty(), versions, reason, folder: folder.map(str::to_owned) }
}

/// Only the window launcher keeps a good board check, in the cache folder. doctor and setup always probe.
pub fn board_check_file(env: &Env, platform: Platform) -> io::Result<String> {
    let join = if platform.is_windows() { win32::join } else { posix::join };
    Ok(join(&[&cache_dir(env, platform, &home_dir()?), "board-check.json"]))
}

/// The arguments of `cached_board_check`. The defaults of the baseline are `board_check_file` and `VERSION`.
#[derive(Clone, Copy)]
pub struct CachedBoardCheck<'a> {
    pub probe: BoardProbe<'a>,
    pub platform: Platform,
    pub file: &'a str,
    pub version: &'a str,
}

impl CachedBoardCheck<'_> {
    /// The kept check is good while this key is the same: the ASB version, the system, the library folders, and the size and time of the tray
    /// program, which an update of ASB changes.
    fn key(&self) -> io::Result<Value> {
        let info = uninterrupted(|| fs::metadata(self.probe.program))?;
        let mtime = js::number(mtime_ms(&info));
        Ok(json!({ "version": self.version, "platform": self.platform.name(), "candidates": self.probe.folders,
            "size": info.len(), "mtimeMs": mtime }))
    }

    /// A file of 1.26.0 names a Python and no program, so it is not good here, and the other way round.
    fn kept(&self) -> Option<BoardCheck> {
        let kept = js::parse(&read_text(self.file).ok()?).ok()?;
        let folder = kept["folder"].as_str().map(str::to_owned);
        let is_known = folder.as_ref().is_none_or(|folder| self.probe.folders.contains(folder));
        if !is_known
            || kept["program"] != self.probe.program
            || js::stringify(&kept["key"]) != js::stringify(&self.key().ok()?)
        {
            return None;
        }
        let versions: BoardVersions = serde_json::from_value(kept["versions"].clone()).ok()?;
        reason(&versions).is_empty().then(|| BoardCheck { ok: true, versions, reason: String::new(), folder })
    }
}

/// The version of ASB.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A good result, or a new `board_check` when the file is missing, not valid, or for other values. A failed check is never kept.
/// A write error never stops the caller.
pub fn cached_board_check(options: CachedBoardCheck) -> BoardCheck {
    if let Some(board) = options.kept() {
        return board;
    }
    let board = board_check(options.probe);
    if board.ok {
        // Without the file, the next start probes again.
        let _ = options.key().and_then(|key| {
            let value = json!({ "program": options.probe.program, "versions": board.versions, "folder": board.folder, "key": key });
            create_private_dir(path::dirname(options.file))?;
            write_atomic(options.file, format!("{}\n", js::stringify(&value)).as_bytes(), 0o600)
        });
    }
    board
}

/// The launcher calls this when the board ends with an error, so that the next start probes again. A missing file is not an error.
/// The launcher shows the text of an error: `rmSync` looks at the path first, and it has own texts for a folder and for the delete itself.
pub fn forget_board_check(file: &str) -> io::Result<()> {
    remove_file_sync(file)
}

/// The result of `engineCheck`. A program that is not there is an empty text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineCheck {
    pub ok: bool,
    pub reason: String,
    pub openssl: String,
    pub xdg_open: String,
}

/// The programs that the engine starts. 1.26.0 also asked for Node.js 20 and SQLite.
pub fn engine_check(env: &Env) -> io::Result<EngineCheck> {
    let find = |name| find_executable(name, Platform::CURRENT, env).map(Option::unwrap_or_default);
    let mut reasons = Vec::new();
    let openssl = find("openssl")?;
    if openssl.is_empty() {
        reasons.push("openssl is not installed.".to_owned());
    }
    let xdg_open = find("xdg-open")?;
    if xdg_open.is_empty() {
        reasons.push("xdg-open is not installed (xdg-utils).".to_owned());
    }
    Ok(EngineCheck { ok: reasons.is_empty(), reason: reasons.join(" "), openssl, xdg_open })
}
