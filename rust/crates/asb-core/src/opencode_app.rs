//! The OpenCode desktop app (scheme `opencode`) and OpenCode Rune (discontinued) open one session from a link:
//! `<scheme>://session?id=<id>`, with no confirm dialog (`src/opencode-rune.mjs`). ASB finds the scheme in a desktop file of the user and
//! never starts the app to detect it. The sessions that a running app shows come from its UI store
//! `$XDG_DATA_HOME/<data folder>/opencode.sqlite`: `rune-opencode.stable` (slug `opencode`), `rune-opencode.beta` (`opencode-rune`),
//! `rune-opencode` (`opencode-dev`, `opencode-dev-local`, and the old Rune).

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use regex::Regex;
use serde_json::Value;

use crate::folder::{is_file, read_dir_sorted};
use crate::js;
use crate::path;
use crate::platform::{Env, Platform, env_text};
use crate::runtime_text::{read_text, uninterrupted};
use crate::safe_file::owned;
use crate::sqlite::with_sqlite_database;
use crate::uri::encode_component;

/// The scheme of each app in the preference order: the official OpenCode app, then the Rune channels stable, beta, dev, local.
/// It is also the only allowlist of the link.
pub const RUNE_SCHEMES: [&str; 5] =
    ["opencode", "opencode-rune-stable", "opencode-rune-beta", "opencode-rune", "opencode-rune-dev"];
const MAX_ID_BYTES: usize = 256;
const HANDLER_TTL_MS: i64 = 60_000;
const SESSIONS_TTL_MS: i64 = 5000;

/// The link of one session, or `None` when the scheme is not an OpenCode app scheme or the ID cannot make one: 1 to 256 UTF-8 bytes and
/// no control character. The ID is percent-encoded.
///
/// The baseline also refuses an ID with a lone surrogate. A `&str` has none, so this check is for the code that makes the text: SQLite gives
/// U+FFFD, as in Node.js, and that is a valid ID here. For an ID from JSON or from UTF-16 units, refuse a text that is not well formed
/// before the conversion (R-23); `js::parse` has already changed it to U+FFFD.
pub fn open_code_rune_link(scheme: &str, id: &str) -> Option<String> {
    let valid =
        RUNE_SCHEMES.contains(&scheme) && (1..=MAX_ID_BYTES).contains(&id.len()) && !id.chars().any(char::is_control);
    valid.then(|| format!("{scheme}://session?id={}", encode_component(id)))
}

/// True only for the canonical link of this ID on an OpenCode app scheme, so a changed link cannot pass.
pub fn is_open_code_rune_link(link: &str, id: &str) -> bool {
    link.split_once("://").is_some_and(|(scheme, _)| open_code_rune_link(scheme, id).as_deref() == Some(link))
}

/// `$XDG_DATA_HOME/applications`, then each folder of `$XDG_DATA_DIRS` + `/applications`. Relative values are ignored, as the spec says.
pub fn application_folders(env: &Env, home: &str) -> Vec<String> {
    xdg_folders(
        env,
        "XDG_DATA_HOME",
        &path::join(&[home, ".local", "share"]),
        "XDG_DATA_DIRS",
        "/usr/local/share:/usr/share",
    )
    .map(|folder| path::join(&[&folder, "applications"]))
    .collect()
}

/// The absolute folders of a `$XDG_*_HOME` and its `$XDG_*_DIRS`.
pub(crate) fn xdg_folders(
    env: &Env,
    home_name: &str,
    home_default: &str,
    dirs_name: &str,
    dirs_default: &str,
) -> impl Iterator<Item = String> {
    let or = |value: &str, default: &str| if value.is_empty() { default.to_owned() } else { value.to_owned() };
    let dirs = or(env_text(env, dirs_name), dirs_default);
    let mut folders = vec![or(env_text(env, home_name), home_default)];
    folders.extend(dirs.split(':').map(str::to_owned));
    folders.into_iter().filter(|folder| path::is_absolute(folder))
}

/// A visible desktop file: its name and its text.
pub(crate) struct DesktopFile {
    pub name: String,
    pub text: String,
}

impl DesktopFile {
    /// The values of a key in all sections.
    pub fn values(&self, key: &'static str) -> impl Iterator<Item = &str> {
        self.lines().filter_map(move |line| line.strip_prefix(key)?.strip_prefix('='))
    }

    /// The file registers this link type.
    pub fn has_mime(&self, mime: &str) -> bool {
        self.mimes().any(|found| found == mime)
    }

    fn mimes(&self) -> impl Iterator<Item = String> {
        self.values("MimeType")
            .flat_map(|value| value.to_lowercase().split(';').map(|mime| js::trim(mime).to_owned()).collect::<Vec<_>>())
    }

    /// The lines of a JavaScript pattern with the `m` flag.
    fn lines(&self) -> impl Iterator<Item = &str> {
        self.text.split(['\n', '\r', '\u{2028}', '\u{2029}'])
    }
}

/// Every visible desktop file of the application folders, in folder order.
pub(crate) fn desktop_files(env: &Env, home: &str) -> Vec<DesktopFile> {
    let mut files = Vec::new();
    for folder in application_folders(env, home) {
        for name in read_dir_sorted(&folder).unwrap_or_default() {
            if !name.ends_with(".desktop") {
                continue;
            }
            // A file that is too large, or that has no end, counts as empty, as in the baseline.
            let text = read_text(path::join(&[&folder, &name])).unwrap_or_default();
            let file = DesktopFile { name, text };
            if !file.lines().any(|line| line == "Hidden=true") {
                files.push(file);
            }
        }
    }
    files
}

/// The window class of the official app (`ai.opencode.desktop`, and `ai.opencode.desktop.dev` for its dev channel).
fn is_official_window_class(value: &str) -> bool {
    value.strip_prefix("ai.opencode.desktop").is_some_and(|channel| {
        channel.is_empty()
            || channel.strip_prefix('.').is_some_and(|name| {
                !name.is_empty() && name.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
            })
    })
}

/// The scheme of the installed OpenCode app or Rune, or `None` when no desktop file registers one. Reads desktop files only, and no
/// process starts.
pub fn find_open_code_rune_handler(env: &Env, home: &str, platform: Platform) -> Option<&'static str> {
    if platform != Platform::Linux {
        return None;
    }
    let mut found = HashSet::new();
    for file in desktop_files(env, home) {
        // `opencode://` is a generic name that another app can claim, so it also needs the window class of the official app.
        let official = file.values("StartupWMClass").any(is_official_window_class);
        found.extend(
            file.mimes()
                .filter_map(|mime| mime.strip_prefix("x-scheme-handler/").map(str::to_owned))
                .filter(|scheme| official || scheme != "opencode"),
        );
    }
    RUNE_SCHEMES.into_iter().find(|scheme| found.contains(*scheme))
}

/// The time of a lookup, and its result, which is empty while the lookup runs.
type KeptHandler = (i64, Arc<OnceLock<Option<&'static str>>>);

static HANDLER: Mutex<Option<KeptHandler>> = Mutex::new(None);

/// One lookup per engine for 60 s, also cleared with the other source checks (a profile save or a removed profile): an app install after
/// the engine start shows within a minute, not on every scan. The kept result does not depend on `env` or `home`.
///
/// A call at the same time waits for the one lookup. The lock is not held during it: a desktop file with no end (a pipe) stops neither a clear nor a
/// lookup after the 60 s, and the result of a lookup that began before a clear is not kept.
pub fn cached_open_code_rune_handler(env: &Env, home: &str, platform: Platform, now_ms: i64) -> Option<&'static str> {
    if platform != Platform::Linux {
        return None;
    }
    let scheme = {
        let mut kept = HANDLER.lock().unwrap_or_else(PoisonError::into_inner);
        let is_fresh = |(at_ms, _): &&KeptHandler| (0..HANDLER_TTL_MS).contains(&(now_ms - at_ms));
        match kept.as_ref().filter(is_fresh) {
            Some((_, scheme)) => scheme.clone(),
            None => kept.insert((now_ms, Arc::default())).1.clone(),
        }
    };
    *scheme.get_or_init(|| find_open_code_rune_handler(env, home, platform))
}

pub fn invalidate_open_code_rune() {
    *HANDLER.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// The data folder (under `$XDG_DATA_HOME`) of each package slug of the official app.
fn app_folder(slug: &str) -> &'static str {
    match slug {
        "opencode" => "rune-opencode.stable",
        "opencode-rune" => "rune-opencode.beta",
        _ => "rune-opencode",
    }
}

/// The data folder of a process: a running official app of this user, or `rune-opencode` for a live old Rune (comm `opencode-rune`).
fn process_app_folder(dir: &str) -> io::Result<Option<&'static str>> {
    // deb/rpm `<root>/bin/<slug>` and AppImage mounts alike have the bundled CLI at `<root>/share/<slug>/opencode-cli`. The standalone
    // CLI and the background server have none.
    static APP_EXE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([^\n\r\u{2028}\u{2029}]+)/bin/(opencode|opencode-dev|opencode-rune|opencode-dev-local)$")
            .expect("a constant pattern")
    });
    if !owned(&uninterrupted(|| fs::metadata(dir))?, Platform::CURRENT) {
        return Ok(None);
    }
    let exe = fs::read_link(path::join(&[dir, "exe"])).unwrap_or_default();
    let exe = exe.to_string_lossy();
    if let Some(app) = APP_EXE.captures(exe.strip_suffix(" (deleted)").unwrap_or(&exe)) {
        let cli = path::join(&[&app[1], "share", &app[2], "opencode-cli"]);
        if is_file(&cli) {
            return Ok(Some(app_folder(&app[2])));
        }
    }
    let comm = fs::read(path::join(&[dir, "comm"]))?;
    Ok(matches!(comm.as_slice(), b"opencode-rune" | b"opencode-rune\n").then_some("rune-opencode"))
}

fn running_app_folders(proc_dir: &str) -> io::Result<BTreeSet<&'static str>> {
    let pids = read_dir_sorted(proc_dir)?.into_iter().filter(|name| name.bytes().all(|byte| byte.is_ascii_digit()));
    // A process can exit during the scan.
    Ok(pids.filter_map(|pid| process_app_folder(&path::join(&[proc_dir, &pid])).ok().flatten()).collect())
}

/// The sessions that the windows of one app show. An error gives no sessions of this store.
fn read_store_sessions(database_path: &str) -> Option<Vec<String>> {
    static SESSION_URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/session/(ses_[A-Za-z0-9]{1,64})$").expect("a constant pattern"));
    let is_window_id = |id: &str| (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric());
    let json_of = |row: &crate::sqlite::Row| js::parse(row.get("value")?.as_str()?).ok();
    let rows = with_sqlite_database(database_path, |database| {
        let settings =
            database.query("SELECT value FROM state WHERE name='opencode.settings' AND key='windowIds' LIMIT 2")?;
        let [settings] = &settings[..] else { return Ok(Vec::new()) };
        let windows = json_of(settings);
        let ids: Option<Vec<&str>> = match &windows {
            Some(Value::Array(ids)) if (1..=16).contains(&ids.len()) => {
                ids.iter().map(|id| id.as_str().filter(|id| is_window_id(id))).collect()
            }
            _ => None,
        };
        let Some(ids) = ids else { return Ok(Vec::new()) };
        let names: Vec<String> = ids.iter().map(|id| format!("'opencode.window.{id}.dat'")).collect();
        database.query(&format!(
            "SELECT value FROM state WHERE name IN ({}) AND key='lastActiveUrl'
      AND length(CAST(value AS BLOB)) <= 4096 LIMIT 17",
            names.join(",")
        ))
    });
    let session_of = |url: Value| Some(SESSION_URL.captures(url.as_str()?)?[1].to_owned());
    Some(rows.ok()?.iter().filter_map(json_of).filter_map(session_of).collect())
}

struct SessionScan {
    proc_dir: String,
    data_home: String,
    at_ms: i64,
    sessions: Arc<HashSet<String>>,
}

/// The OpenCode sessions that a running app shows now, from one scan in 5 s. `proc_dir` is `/proc` outside tests.
pub fn open_code_rune_sessions(
    platform: Platform,
    proc_dir: &str,
    env: &Env,
    home: &str,
    now_ms: i64,
) -> Arc<HashSet<String>> {
    static SCAN: Mutex<Option<SessionScan>> = Mutex::new(None);
    if platform != Platform::Linux {
        return Arc::default();
    }
    let data_home = match env_text(env, "XDG_DATA_HOME") {
        folder if path::is_absolute(folder) => folder.to_owned(),
        _ => path::join(&[home, ".local", "share"]),
    };
    // Callers at the same time wait here for the one scan.
    let mut kept = SCAN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(scan) = &*kept
        && scan.proc_dir == proc_dir
        && scan.data_home == data_home
        && (0..SESSIONS_TTL_MS).contains(&(now_ms - scan.at_ms))
    {
        return scan.sessions.clone();
    }
    let folders = running_app_folders(proc_dir).unwrap_or_default();
    let stores = folders.into_iter().map(|folder| path::join(&[&data_home, folder, "opencode.sqlite"]));
    let sessions: Arc<HashSet<String>> =
        Arc::new(stores.filter_map(|store| read_store_sessions(&store)).flatten().collect());
    *kept = Some(SessionScan { proc_dir: proc_dir.to_owned(), data_home, at_ms: now_ms, sessions: sessions.clone() });
    sessions
}
