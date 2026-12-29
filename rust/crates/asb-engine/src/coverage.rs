//! The ASB Bridge coverage of the group (`src/bridge-coverage.mjs`): the state of each enabled app profile of this machine from `asb bridge status
//! --json`, its install, and the states that the members send.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use asb_core::claude::desktop::default_claude_projects_dir;
use asb_core::js::{self, Lossless, Units};
use asb_core::machine_group::{object, text, text_of};
use asb_core::path::{self, posix, win32};
use asb_core::platform::Platform;
use asb_core::reader::LoadError;
use asb_core::row::{Row, key};
use asb_core::sources::AppSource;
use serde_json::json;
use tokio::task::{JoinSet, spawn_local};
use tokio::time::timeout;

use crate::gateway::PeerReply;
use crate::group::{MachineGroup, PeerCall};
use crate::snapshot::SharedBoard;
use crate::tasks::run_to_end;
use crate::usage::{Clock, LocalFuture, Shared};

pub const BRIDGE_STATES: [&str; 9] =
    ["ready", "update", "hooks", "off", "nobun", "missing", "conflict", "old-app", "unknown"];
/// The providers of the v1 member route. Older members reject new ones.
const MEMBER_PROVIDERS: [&str; 3] = [CODEX, CLAUDE, OPENCODE];
const CODEX: &str = "codex";
const CLAUDE: &str = "claude-desktop-code";
const OPENCODE: &str = "opencode";
const AGY: &str = "antigravity";
const CHECK_ERROR: &str = "ASB cannot check ASB Bridge. Run asb bridge status in a terminal.";
const CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";

const STATUS_TIMEOUT: Duration = Duration::from_secs(30);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const MEMBER_TIMEOUT: Duration = Duration::from_secs(4);
/// In UTF-16 units.
const MAX_OUTPUT: isize = 4_000;

/// The status of the Bridge has a form that the check cannot read, or the process folder is gone.
#[derive(Debug, PartialEq, Eq)]
pub struct CheckFailed;

/// `value[key]`, which fails for `null` and for an absent value.
fn field<'a>(value: Option<&'a Lossless>, key: &str) -> Result<Option<&'a Lossless>, CheckFailed> {
    match value {
        None | Some(Lossless::Null) => Err(CheckFailed),
        Some(value) => Ok(value.get(key)),
    }
}

/// `value?.[key]`
fn optional<'a>(value: Option<&'a Lossless>, key: &str) -> Option<&'a Lossless> {
    value?.get(key)
}

fn truthy(value: Option<&Lossless>) -> bool {
    match value {
        None | Some(Lossless::Null) => false,
        Some(Lossless::Bool(value)) => *value,
        Some(Lossless::Number(value)) => *value != 0.0 && !value.is_nan(),
        Some(Lossless::String(text)) => !text.is_empty(),
        Some(Lossless::Array(_) | Lossless::Object(_)) => true,
    }
}

fn is_text(value: Option<&Lossless>, wanted: &str) -> bool {
    matches!(value, Some(Lossless::String(text)) if *text == Units::from(wanted))
}

fn is_true(value: Option<&Lossless>) -> bool {
    value == Some(&Lossless::Bool(true))
}

/// `value || []` as a list; it fails for another type.
fn list_or_empty(value: Option<&Lossless>) -> Result<&[Lossless], CheckFailed> {
    match value {
        Some(Lossless::Array(items)) => Ok(items),
        value if truthy(value) => Err(CheckFailed),
        _ => Ok(&[]),
    }
}

/// `value ?? null`
fn or_null(value: Option<&Lossless>) -> Lossless {
    value.cloned().unwrap_or(Lossless::Null)
}

/// `path.resolve(value)` with the rules of the platform.
fn resolve(value: &str, platform: Platform) -> Result<String, CheckFailed> {
    if platform.is_windows() {
        // A path with a drive does not need the process folder, but only `resolve` knows it.
        return Ok(win32::resolve(&path::current_dir().map_err(|_| CheckFailed)?, &[value]));
    }
    let folder =
        if posix::is_absolute(value) { String::new() } else { path::current_dir().map_err(|_| CheckFailed)? };
    Ok(posix::resolve(&folder, &[value]))
}

fn is_same_path(a: Option<&Lossless>, b: &str, platform: Platform) -> Result<bool, CheckFailed> {
    let Some(a) = text_of(a) else { return Ok(false) };
    let (a, b) = (resolve(&a, platform)?, resolve(b, platform)?);
    Ok(if platform.is_windows() { a.to_lowercase() == b.to_lowercase() } else { a == b })
}

fn is_conflict(state: Option<&Lossless>) -> bool {
    is_text(state, "foreign") || is_text(state, "modified")
}

/// The entry of a list whose `home` is this folder.
fn entry_of<'a>(list: &'a [Lossless], home: &str, platform: Platform) -> Result<Option<&'a Lossless>, CheckFailed> {
    for entry in list {
        if is_same_path(field(Some(entry), "home")?, home, platform)? {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

/// The Claude config folder of a source.
fn claude_home(source: &AppSource, platform: Platform, home: &str) -> String {
    let projects = Some(source.projects_dir()).filter(|folder| !folder.is_empty());
    let projects = projects.unwrap_or_else(|| default_claude_projects_dir(home));
    if platform.is_windows() { win32::dirname(&projects).to_owned() } else { posix::dirname(&projects).to_owned() }
}

/// What `asb bridge install` gets for a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub args: Vec<String>,
    /// `CLAUDE_CONFIG_DIR` for a Claude folder that is not the default one.
    pub claude_config_dir: Option<String>,
}

impl Install {
    fn new(args: &[&str]) -> Self {
        Self { args: args.iter().map(|arg| (*arg).to_owned()).collect(), claude_config_dir: None }
    }

    fn env(&self) -> Vec<(String, String)> {
        self.claude_config_dir.iter().map(|folder| (CLAUDE_CONFIG_DIR.to_owned(), folder.clone())).collect()
    }

    fn to_json(&self) -> Lossless {
        let args = self.args.iter().map(|arg| text(arg)).collect();
        let env = self.claude_config_dir.iter().map(|folder| (CLAUDE_CONFIG_DIR, text(folder)));
        object([("args", Lossless::Array(args)), ("env", object(env))])
    }
}

/// The coverage of one profile of this machine.
#[derive(Clone, Debug, PartialEq)]
pub struct CoverageApp {
    pub source_id: Units,
    pub label: Units,
    pub provider: String,
    /// One of `BRIDGE_STATES`.
    pub state: &'static str,
    /// These two are what `asb bridge status` gives. `None` has no key in the JSON.
    pub version: Option<Lossless>,
    pub live: Option<Lossless>,
    pub install: Install,
    pub command: Option<String>,
    pub can_install: bool,
}

impl CoverageApp {
    /// Without install data and paths, for the members.
    fn report_json(&self) -> Lossless {
        self.fields(None)
    }

    pub fn to_json(&self) -> Lossless {
        self.fields(Some(&self.install))
    }

    fn fields(&self, install: Option<&Install>) -> Lossless {
        let command = self.command.as_deref().map_or(Lossless::Null, text);
        let entries = [
            Some(("sourceId", self.source_id.clone().into())),
            Some(("label", self.label.clone().into())),
            Some(("provider", text(&self.provider))),
            Some(("state", text(self.state))),
            self.version.clone().map(|version| ("version", version)),
            self.live.clone().map(|live| ("live", live)),
            install.map(|install| ("install", install.to_json())),
            Some(("command", command)),
            install.map(|_| ("canInstall", Lossless::Bool(self.can_install))),
        ];
        object(entries.into_iter().flatten())
    }
}

struct AppState {
    state: &'static str,
    version: Option<Lossless>,
    live: Option<Lossless>,
    install: Install,
}

fn codex_app(
    status: Option<&Lossless>,
    source: &AppSource,
    threads: &[Row],
    platform: Platform,
) -> Result<AppState, CheckFailed> {
    let home = source.data_dir();
    let Some(Lossless::Array(list)) = field(status, "codex")? else { return Err(CheckFailed) };
    let item = entry_of(list, &home, platform)?;
    let plugin = optional(item, "plugin");
    let state = if item.is_none() {
        "missing"
    } else if truthy(optional(item, "oldPlugin")) || is_conflict(optional(item, "skill")) {
        "conflict"
    } else if !truthy(field(plugin, "installed")?) {
        "missing"
    } else if !truthy(optional(plugin, "enabled")) {
        "off"
    } else if optional(item, "bunOnAppServerPath") == Some(&Lossless::Bool(false)) {
        "nobun"
    } else if !truthy(optional(plugin, "versionMatches")) || !is_true(optional(item, "skillCurrent")) {
        "update"
    } else {
        let hooks = optional(item, "hooks");
        let has_hooks = truthy(field(hooks, "session_start")?) && truthy(optional(hooks, "session_end"));
        if has_hooks { "ready" } else { "hooks" }
    };
    let source_id = source.id();
    let is_live = |id: &Lossless| {
        let Some(id) = text_of(Some(id)) else { return false };
        let first = |row: &Row, names: [&str; 2]| {
            names.into_iter().map(|name| row.text(name)).find(|text| !text.is_empty()).unwrap_or("").to_owned()
        };
        threads.iter().any(|row| {
            row.text(key::PROVIDER) == CODEX
                && first(row, [key::EXTERNAL_ID, key::ID]) == id
                && first(row, [key::SOURCE_ID, key::PROVIDER]) == source_id
        })
    };
    let live = list_or_empty(field(status, "liveReceiverSessions")?)?.iter().filter(|id| is_live(id)).count();
    let version = if item.is_some() { field(plugin, "version")? } else { None };
    Ok(AppState {
        state,
        version: Some(or_null(version)),
        live: Some(Lossless::Number(live as f64)),
        install: Install::new(&["--codex-home", &resolve(&home, platform)?]),
    })
}

fn claude_app(
    status: Option<&Lossless>,
    source: &AppSource,
    platform: Platform,
    home_folder: &str,
) -> Result<AppState, CheckFailed> {
    let home = claude_home(source, platform, home_folder);
    let item = entry_of(list_or_empty(field(status, "claudeHomes")?)?, &home, platform)?;
    let skill = optional(item, "skill");
    let state = if item.is_none() {
        "unknown"
    } else if is_conflict(skill) {
        "conflict"
    } else if is_text(skill, "missing") {
        "missing"
    } else if !is_true(optional(item, "skillCurrent")) {
        "update"
    } else {
        "ready"
    };
    let version = match state {
        "ready" => field(field(status, "opencode")?, "expectedVersion")?.cloned(),
        _ => Some(Lossless::Null),
    };
    let default_home = field(field(status, "claude")?, "home")?;
    let mut install = Install::new(&["--claude"]);
    if !is_same_path(default_home, &home, platform)? {
        install.claude_config_dir = Some(resolve(&home, platform)?);
    }
    Ok(AppState { state, version, live: Some(Lossless::Null), install })
}

fn opencode_app(status: Option<&Lossless>) -> Result<AppState, CheckFailed> {
    let app = field(status, "opencode")?;
    let plugin = field(app, "plugin")?;
    let state = if is_conflict(plugin) {
        "conflict"
    } else if is_text(plugin, "missing") {
        "missing"
    } else if truthy(optional(app, "warning")) {
        "old-app"
    } else if !truthy(optional(app, "versionMatches")) || !is_true(optional(app, "skillCurrent")) {
        "update"
    } else {
        "ready"
    };
    // `(sessions || []).length`
    let live = match optional(app, "liveReceiverSessions") {
        sessions if !truthy(sessions) => Some(Lossless::Number(0.0)),
        Some(Lossless::Array(sessions)) => Some(Lossless::Number(sessions.len() as f64)),
        Some(Lossless::String(text)) => Some(Lossless::Number(text.len() as f64)),
        sessions => optional(sessions, "length").cloned(),
    };
    Ok(AppState {
        state,
        version: Some(or_null(optional(app, "version"))),
        live,
        install: Install::new(&["--opencode"]),
    })
}

fn agy_app(status: Option<&Lossless>) -> Result<AppState, CheckFailed> {
    let app = field(status, "agy")?;
    let has = |name: &str| truthy(optional(app, name));
    let files = optional(app, "files");
    let state = if !has("detected") {
        "missing"
    } else if !has("listOk") {
        "unknown"
    } else if is_conflict(files) {
        "conflict"
    } else if !has("bun") {
        "nobun"
    } else if !is_text(optional(app, "hook"), "installed") {
        "hooks"
    } else if !has("registered") || is_text(files, "missing") {
        "missing"
    } else if !has("enabled") {
        "off"
    } else if !has("versionMatches") {
        "update"
    } else {
        "ready"
    };
    let live = optional(app, "liveReceivers").filter(|live| **live != Lossless::Null);
    Ok(AppState {
        state,
        version: Some(or_null(optional(app, "version"))),
        live: Some(live.cloned().unwrap_or(Lossless::Number(0.0))),
        install: Install::new(&["--agy"]),
    })
}

/// The coverage of the enabled sources. `status` is the JSON of `asb bridge status --json`, which can have any form.
pub fn coverage_apps(
    status: &Lossless,
    sources: &[AppSource],
    threads: &[Row],
    platform: Platform,
    home: &str,
) -> Result<Vec<CoverageApp>, CheckFailed> {
    let status = Some(status);
    let mut apps = Vec::new();
    for source in sources.iter().filter(|source| source.is_enabled()) {
        let provider = source.provider();
        let app = match provider.as_str() {
            CODEX => codex_app(status, source, threads, platform)?,
            CLAUDE => claude_app(status, source, platform, home)?,
            OPENCODE => opencode_app(status)?,
            AGY if platform == Platform::Linux => agy_app(status)?,
            _ => continue,
        };
        let names = ["label", "name", "id"].map(|name| source.units(name));
        let label = names.into_iter().find(|name| !name.is_empty()).unwrap_or_else(|| "".into());
        let is_detected = provider != AGY || is_true(optional(optional(status, "agy"), "detected"));
        apps.push(CoverageApp {
            source_id: source.units("id"),
            label,
            state: app.state,
            version: app.version,
            live: app.live,
            command: install_command(&provider, &app.install, platform, home)?,
            install: app.install,
            can_install: matches!(app.state, "missing" | "update") && is_detected,
            provider,
        });
    }
    Ok(apps)
}

/// The path of `target` below the home folder; `None` when it is not below it. The home folder itself is empty.
fn below_home(home: &str, target: &str, platform: Platform) -> Result<Option<String>, CheckFailed> {
    let (home, target) = (resolve(home, platform)?, resolve(target, platform)?);
    let is_windows = platform.is_windows();
    let sep = if is_windows { '\\' } else { '/' };
    let parts =
        |path: &str| -> Vec<String> { path.split(sep).filter(|part| !part.is_empty()).map(str::to_owned).collect() };
    let (home, target) = (parts(&home), parts(&target));
    let is_same = |(a, b): (&String, &String)| if is_windows { a.to_lowercase() == b.to_lowercase() } else { a == b };
    let is_below = home.len() <= target.len() && home.iter().zip(&target).all(is_same);
    Ok(is_below.then(|| target[home.len()..].join(sep.encode_utf8(&mut [0; 4]))))
}

/// A command line for a terminal of that machine; `None` when a path is outside the home folder or needs quotes.
pub fn install_command(
    provider: &str,
    install: &Install,
    platform: Platform,
    home: &str,
) -> Result<Option<String>, CheckFailed> {
    let is_windows = platform.is_windows();
    let place = |target: &str| -> Result<Option<String>, CheckFailed> {
        let allowed: &[u8] = if is_windows { b"._\\ -" } else { b"._/-" };
        let is_plain = |rest: &str| rest.bytes().all(|byte| byte.is_ascii_alphanumeric() || allowed.contains(&byte));
        Ok(match below_home(home, target, platform)?.as_deref() {
            Some("") if is_windows => Some("\"$env:USERPROFILE\"".to_owned()),
            Some("") => Some("~".to_owned()),
            // Also for a name that starts with two dots, as in 1.26.0.
            Some(rest) if rest.starts_with("..") || !is_plain(rest) => None,
            Some(rest) if is_windows => Some(format!("\"$env:USERPROFILE\\{rest}\"")),
            Some(rest) => Some(format!("~/{rest}")),
            None => None,
        })
    };
    let claude = "asb bridge install --claude";
    Ok(match (provider, &install.claude_config_dir) {
        (CODEX, _) => {
            let home = place(install.args.get(1).map_or("", String::as_str))?;
            home.map(|home| format!("asb bridge install --codex-home {home}"))
        }
        (AGY, _) => Some("asb bridge install --agy".to_owned()),
        (OPENCODE, _) => Some("asb bridge install --opencode".to_owned()),
        (_, Some(folder)) if is_windows => {
            place(folder)?.map(|folder| format!("$env:{CLAUDE_CONFIG_DIR} = {folder}; {claude}"))
        }
        (_, Some(folder)) => place(folder)?.map(|folder| format!("{CLAUDE_CONFIG_DIR}={folder} {claude}")),
        _ => Some(claude.to_owned()),
    })
}

/// The body of an install request.
enum Choice<'a> {
    All,
    Source(&'a Units),
}

fn install_choice(body: &Lossless) -> Option<Choice<'_>> {
    let Lossless::Object(fields) = body else { return None };
    if fields.len() != 1 {
        return None;
    }
    if is_true(body.get("all")) {
        return Some(Choice::All);
    }
    match body.get("sourceId") {
        Some(Lossless::String(id)) if (1..=80).contains(&id.len()) => Some(Choice::Source(id)),
        _ => None,
    }
}

/// The body of `GET /peer/v1/bridge` from a member.
pub fn valid_report(body: &Lossless) -> bool {
    let is_short =
        |value: Option<&Lossless>, max: usize| matches!(value, Some(Lossless::String(text)) if text.len() <= max);
    let is_one_of =
        |value: Option<&Lossless>, names: &[&str]| text_of(value).is_some_and(|text| names.contains(&&*text));
    let is_null = |value: Option<&Lossless>| value == Some(&Lossless::Null);
    let is_live = |value: Option<&Lossless>| matches!(value, Some(Lossless::Number(live)) if live.fract() == 0.0 && (0.0..=10_000.0).contains(live));
    let has_control = |value: Option<&Lossless>| {
        let is_control = |unit: &u16| matches!(unit, 0..=0x1f | 0x7f..=0x9f);
        matches!(value, Some(Lossless::String(text)) if text.as_slice().iter().any(is_control))
    };
    let is_app = |app: &Lossless| {
        // Each check below fails for an absent field, so this also excludes other fields.
        matches!(app, Lossless::Object(fields) if fields.len() == 7)
            && is_short(app.get("sourceId"), 80)
            && truthy(app.get("sourceId"))
            && is_short(app.get("label"), 80)
            && is_one_of(app.get("provider"), &MEMBER_PROVIDERS)
            && is_one_of(app.get("state"), &BRIDGE_STATES)
            && (is_null(app.get("version")) || is_short(app.get("version"), 40))
            && (is_null(app.get("live")) || is_live(app.get("live")))
            && (is_null(app.get("command")) || is_short(app.get("command"), 300) && !has_control(app.get("command")))
    };
    body.get("api") == Some(&Lossless::Number(1.0))
        && is_short(body.get("asbVersion"), 40)
        && is_short(body.get("expectedVersion"), 40)
        && matches!(body.get("checkedAtMs"), Some(Lossless::Number(at)) if at.is_finite())
        && (body.get("error").is_none() || is_text(body.get("error"), "check"))
        && matches!(body.get("apps"), Some(Lossless::Array(apps)) if apps.len() <= 32 && apps.iter().all(is_app))
}

/// An app of a member for the board: no half emoji, and no install.
fn member_app(app: &Lossless) -> Lossless {
    let Lossless::Object(fields) = app else { return app.clone() };
    let mut fields = fields.clone();
    for value in fields.values_mut() {
        if let Lossless::String(units) = value {
            *units = units.to_string_lossy().as_str().into();
        }
    }
    fields.insert("canInstall".into(), Lossless::Bool(false));
    Lossless::Object(fields)
}

/// The end of one run of the `asb bridge` command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliRun {
    /// `None` for a run with no exit code: a signal, or a time limit.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// One run of `asb bridge`: the arguments, and the variables that it gets with the ones of the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliCall {
    pub args: Vec<String>,
    pub timeout: Duration,
    pub env: Vec<(String, String)>,
}

/// This machine in a reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnMachine {
    pub machine_id: String,
    pub name: String,
    pub asb_version: String,
}

/// What the coverage needs of the machine group.
pub trait CoverageGroup {
    /// The `members` of the status of the group, with this machine; `None` when the status fails.
    fn members(&self) -> LocalFuture<Option<Vec<Lossless>>>;
    /// The status and the body of `GET /peer/v1/bridge` of a member; `None` for no reply.
    fn bridge_of(&self, machine_id: &str) -> LocalFuture<Option<(u16, Lossless)>>;
}

impl CoverageGroup for MachineGroup {
    fn members(&self) -> LocalFuture<Option<Vec<Lossless>>> {
        let group = self.clone();
        Box::pin(async move {
            match group.status().await.ok()?.json.get("members") {
                Some(Lossless::Array(members)) => Some(members.clone()),
                _ => None,
            }
        })
    }

    fn bridge_of(&self, machine_id: &str) -> LocalFuture<Option<(u16, Lossless)>> {
        let (group, machine_id) = (self.clone(), machine_id.to_owned());
        Box::pin(async move {
            let change = |call| PeerCall { timeout: MEMBER_TIMEOUT, ..call };
            let reply = group.fetch_from(&machine_id, "/peer/v1/bridge", change).await.ok()?;
            Some((reply.status, reply.body))
        })
    }
}

/// The settings of the coverage. `new` has the times of the engine; tests change single members.
pub struct CoverageOptions {
    pub run_cli: Box<dyn Fn(CliCall) -> LocalFuture<io::Result<CliRun>>>,
    pub read_sources: Box<dyn Fn() -> LocalFuture<Vec<AppSource>>>,
    pub read_board: Box<dyn Fn() -> LocalFuture<Result<SharedBoard, LoadError>>>,
    pub machine: Box<dyn Fn() -> OwnMachine>,
    pub platform: Platform,
    pub home: String,
    pub group: Option<Rc<dyn CoverageGroup>>,
    /// `MemberRelay::remote_peers`
    pub remote_peers: Option<Box<dyn Fn() -> Lossless>>,
    pub now: Clock,
    pub ttl_ms: i64,
    pub member_ttl_ms: i64,
    /// The time of `status`.
    pub wait: Duration,
    /// The time of `report`: shorter than the 4 s of the asking machine, which then shows checking and asks again.
    pub report_wait: Duration,
}

impl CoverageOptions {
    pub fn new(
        run_cli: Box<dyn Fn(CliCall) -> LocalFuture<io::Result<CliRun>>>,
        read_sources: Box<dyn Fn() -> LocalFuture<Vec<AppSource>>>,
        read_board: Box<dyn Fn() -> LocalFuture<Result<SharedBoard, LoadError>>>,
        machine: Box<dyn Fn() -> OwnMachine>,
        platform: Platform,
        home: &str,
    ) -> Self {
        Self {
            run_cli,
            read_sources,
            read_board,
            machine,
            platform,
            home: home.to_owned(),
            group: None,
            remote_peers: None,
            now: Arc::new(js::now_ms),
            ttl_ms: 60_000,
            member_ttl_ms: 60_000,
            wait: Duration::from_secs(10),
            report_wait: Duration::from_millis(2_500),
        }
    }
}

/// The last check of this machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub checked_at_ms: i64,
    /// `None` after a failed check: a reply has only the fixed text.
    pub found: Option<Found>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// As `asb bridge status` gives it.
    pub expected_version: Option<Lossless>,
    pub has_bun: bool,
    pub apps: Vec<CoverageApp>,
}

impl Check {
    pub fn apps(&self) -> &[CoverageApp] {
        self.found.as_ref().map_or(&[], |found| &found.apps)
    }

    /// `result.expectedVersion || ''`
    fn version_text(&self) -> Lossless {
        let version = self.found.as_ref().and_then(|found| found.expected_version.as_ref());
        version.filter(|version| truthy(Some(version))).cloned().unwrap_or_else(|| text(""))
    }
}

/// The last state of a member.
struct MemberValue {
    state: &'static str,
    /// These come from the member.
    checked_at_ms: Lossless,
    expected_version: Lossless,
    apps: Lossless,
    live: Lossless,
    error: Option<Units>,
}

impl MemberValue {
    fn new(state: &'static str) -> Self {
        Self {
            state,
            checked_at_ms: Lossless::Null,
            expected_version: text(""),
            apps: Lossless::Array(Vec::new()),
            live: Lossless::Null,
            error: None,
        }
    }

    fn error(name: &Units, before: &str, after: &str) -> Self {
        Self { error: Some(name.between(before, after)), ..Self::new("error") }
    }
}

struct Cached {
    value: Rc<MemberValue>,
    at_ms: i64,
}

#[derive(Default)]
struct State {
    result: Option<Rc<Check>>,
    running: Option<Shared<Rc<Check>>>,
    is_installing: bool,
    /// The last finished value of each member, and the request in flight.
    cache: HashMap<String, Cached>,
    in_flight: HashMap<String, Shared<Rc<MemberValue>>>,
}

struct Inner {
    options: CoverageOptions,
    state: RefCell<State>,
}

/// The coverage. A clone is the same one. Only a call starts a check: no timer and no work in the background. It needs a `LocalSet`.
#[derive(Clone)]
pub struct Coverage(Rc<Inner>);

/// Ends an install also when its work ends without a reply.
struct Installing(Coverage);

impl Drop for Installing {
    fn drop(&mut self) {
        self.0.0.state.borrow_mut().is_installing = false;
    }
}

/// The ID of a member of the group.
fn id_of(member: &Lossless) -> String {
    text_of(member.get("machineId")).unwrap_or_default()
}

fn name_of(member: &Lossless) -> Units {
    match member.get("name") {
        Some(Lossless::String(name)) => name.clone(),
        _ => "".into(),
    }
}

fn error_reply(status: u16, error: &str) -> PeerReply {
    PeerReply::new(status, json!({ "error": error }))
}

/// The values with no repeats, in the order of the first ones.
fn unique<T: PartialEq>(values: impl Iterator<Item = T>) -> Vec<T> {
    let mut list = Vec::new();
    for value in values {
        if !list.contains(&value) {
            list.push(value);
        }
    }
    list
}

impl Coverage {
    pub fn new(options: CoverageOptions) -> Self {
        Self(Rc::new(Inner { options, state: RefCell::default() }))
    }

    fn now(&self) -> i64 {
        (self.0.options.now)()
    }

    async fn read_status(&self) -> Option<(i64, Found)> {
        let options = &self.0.options;
        let sources = (options.read_sources)().await;
        let claude = sources.iter().filter(|source| source.is_enabled() && source.provider() == CLAUDE);
        let homes = unique(claude.map(|source| claude_home(source, options.platform, &options.home)));
        let homes = homes.into_iter().flat_map(|home| ["--claude-home".to_owned(), home]);
        let args = ["status", "--json"].map(str::to_owned).into_iter().chain(homes).collect();
        let run = (options.run_cli)(CliCall { args, timeout: STATUS_TIMEOUT, env: Vec::new() }).await.ok()?;
        if run.code != Some(0) {
            return None;
        }
        let status = js::parse_lossless(&run.stdout).ok()?;
        let checked_at_ms = self.now();
        let opencode = field(Some(&status), "opencode").ok()?;
        let expected_version = field(opencode, "expectedVersion").ok()?.cloned();
        let has_bun = truthy(optional(status.get("versions"), "bun"));
        let board = (options.read_board)().await.ok()?;
        let board = board.borrow();
        let apps = coverage_apps(&status, &sources, &board.threads, options.platform, &options.home).ok()?;
        Some((checked_at_ms, Found { expected_version, has_bun, apps }))
    }

    /// The state of this machine: the last one for a minute, or a new check. `is_forced` always checks. The calls during a check share it.
    pub fn local(&self, is_forced: bool) -> impl Future<Output = Rc<Check>> + use<> {
        let kept = self.local_or_running(is_forced);
        let coverage = self.clone();
        async move {
            match kept {
                Ok(result) => result,
                // A check always ends with a value; the program ends when there is none.
                Err(running) => running
                    .wait()
                    .await
                    .unwrap_or_else(|| Rc::new(Check { checked_at_ms: coverage.now(), found: None })),
            }
        }
    }

    fn local_or_running(&self, is_forced: bool) -> Result<Rc<Check>, Shared<Rc<Check>>> {
        let now = self.now();
        let mut state = self.0.state.borrow_mut();
        if let Some(running) = &state.running {
            return Err(running.clone());
        }
        let is_kept = |result: &&Rc<Check>| !is_forced && now - result.checked_at_ms < self.0.options.ttl_ms;
        if let Some(result) = state.result.as_ref().filter(is_kept) {
            return Ok(result.clone());
        }
        let coverage = self.clone();
        let running = Shared::spawn(async move {
            let check = coverage.clone();
            // In its own task: a panic is a failed check, as each error of 1.26.0.
            let read = spawn_local(async move { check.read_status().await }).await.ok().flatten();
            let (checked_at_ms, found) = match read {
                Some((at_ms, found)) => (at_ms, Some(found)),
                None => (coverage.now(), None),
            };
            let result = Rc::new(Check { checked_at_ms, found });
            let mut state = coverage.0.state.borrow_mut();
            state.result = Some(result.clone());
            state.running = None;
            result
        });
        state.running = Some(running.clone());
        Err(running)
    }

    fn member_value(&self, reply: Option<(u16, Lossless)>, member: &Lossless) -> MemberValue {
        let name = name_of(member);
        match reply {
            Some((200, body)) if !valid_report(&body) => {
                MemberValue::error(&name, "", " sent a bridge state that ASB cannot read.")
            }
            Some((200, body)) => {
                let checked_at_ms = or_null(body.get("checkedAtMs"));
                if body.get("error").is_some() {
                    let error = MemberValue::error(&name, "ASB on ", " cannot check ASB Bridge.");
                    return MemberValue { checked_at_ms, ..error };
                }
                let Some(Lossless::Array(apps)) = body.get("apps") else { return MemberValue::new("ok") };
                MemberValue {
                    checked_at_ms,
                    expected_version: or_null(body.get("expectedVersion")),
                    apps: Lossless::Array(apps.iter().map(member_app).collect()),
                    ..MemberValue::new("ok")
                }
            }
            Some((404, _)) => {
                // No relay list: no count.
                let peers = self.0.options.remote_peers.as_ref().map(|peers| peers());
                let live = match peers.as_ref().and_then(|value| value.get("peers")) {
                    Some(Lossless::Array(peers)) => {
                        let is_there = |peer: &&Lossless| peer.get("machineId") == member.get("machineId");
                        Lossless::Number(peers.iter().filter(is_there).count() as f64)
                    }
                    _ => Lossless::Null,
                };
                MemberValue { live, ..MemberValue::new("old") }
            }
            Some((503, _)) => MemberValue::new("checking"),
            _ => MemberValue::error(&name, "ASB cannot get the bridge state of ", "."),
        }
    }

    fn fetch_member(&self, group: &Rc<dyn CoverageGroup>, member: &Lossless) -> Shared<Rc<MemberValue>> {
        let id = id_of(member);
        if let Some(running) = self.0.state.borrow().in_flight.get(&id) {
            return running.clone();
        }
        let request = group.bridge_of(&id);
        let (coverage, member, own_id) = (self.clone(), member.clone(), id.clone());
        let running = Shared::spawn(async move {
            // In its own task: a panic is a failed request.
            let reply = spawn_local(request).await.ok().flatten();
            let value = Rc::new(coverage.member_value(reply, &member));
            let at_ms = coverage.now();
            let mut state = coverage.0.state.borrow_mut();
            state.in_flight.remove(&own_id);
            // A member that checks now is asked again at the next call.
            if value.state == "checking" {
                state.cache.remove(&own_id);
            } else {
                state.cache.insert(own_id, Cached { value: value.clone(), at_ms });
            }
            value
        });
        self.0.state.borrow_mut().in_flight.insert(id, running.clone());
        running
    }

    /// `GET /api/bridge`: this machine and the members, in the order of the group.
    pub async fn status(&self, is_forced: bool) -> Lossless {
        let options = &self.0.options;
        // With no member list: this machine only.
        let mut members = match &options.group {
            Some(group) => group.members().await.unwrap_or_default(),
            None => Vec::new(),
        };
        members.retain(|member| !truthy(member.get("isSelf")));
        let ids: Vec<String> = members.iter().map(id_of).collect();
        self.0.state.borrow_mut().cache.retain(|id, _| ids.contains(id));

        let finished = Rc::new(RefCell::new(HashMap::new()));
        let mut waits = JoinSet::new();
        let is_offline = |member: &Lossless| member.get("online") == Some(&Lossless::Bool(false));
        for (member, id) in members.iter().zip(&ids) {
            let Some(group) = options.group.as_ref().filter(|_| !is_offline(member)) else { continue };
            let is_kept = {
                let (now, state) = (self.now(), self.0.state.borrow());
                let is_new = |cached: &Cached| now - cached.at_ms < options.member_ttl_ms;
                !is_forced && !state.in_flight.contains_key(id) && state.cache.get(id).is_some_and(is_new)
            };
            if !is_kept {
                let (request, finished, id) = (self.fetch_member(group, member).wait(), finished.clone(), id.clone());
                waits.spawn_local(async move {
                    if let Some(value) = request.await {
                        finished.borrow_mut().insert(id, value);
                    }
                });
            }
        }
        let local = self.local(is_forced);
        waits.spawn_local(async move { drop(local.await) });
        // One end time for all the work of this call. The work itself goes on.
        let _ = timeout(options.wait, async { while waits.join_next().await.is_some() {} }).await;
        drop(waits);

        let own = (options.machine)();
        let last_ok_at_ms = self.now();
        let state = self.0.state.borrow();
        let result = state.result.as_deref();
        let version = result.map_or_else(|| text(""), Check::version_text);
        let (name, error) = match result {
            None => ("checking", None),
            Some(Check { found: None, .. }) => ("error", Some(("error", text(CHECK_ERROR)))),
            Some(_) => ("ok", None),
        };
        let fields = [
            ("machineId", text(&own.machine_id)),
            ("name", text(&own.name)),
            ("isSelf", Lossless::Bool(true)),
            ("online", Lossless::Bool(true)),
            ("lastOkAtMs", Lossless::Number(last_ok_at_ms as f64)),
            ("asbVersion", text(&own.asb_version)),
            ("expectedVersion", version.clone()),
            ("state", text(name)),
            ("checking", Lossless::Bool(state.running.is_some())),
            ("checkedAtMs", result.map_or(Lossless::Null, |result| Lossless::Number(result.checked_at_ms as f64))),
            ("apps", Lossless::Array(result.map_or(&[][..], Check::apps).iter().map(CoverageApp::to_json).collect())),
            ("live", Lossless::Null),
        ];
        let mut machines = vec![object(fields.into_iter().chain(error))];
        let finished = finished.borrow();
        for (member, id) in members.iter().zip(&ids) {
            let cached = state.cache.get(id).map(|cached| &cached.value);
            machines.push(match finished.get(id) {
                _ if is_offline(member) => machine_json(member, &MemberValue::new("offline"), false),
                Some(value) => machine_json(member, value, value.state == "checking"),
                // A request in flight shows the last value; with no value yet, the member is checking.
                None => match cached {
                    Some(value) => machine_json(member, value, state.in_flight.contains_key(id)),
                    None => machine_json(member, &MemberValue::new("checking"), true),
                },
            });
        }
        object([("api", Lossless::Number(1.0)), ("expectedVersion", version), ("machines", Lossless::Array(machines))])
    }

    /// `GET /peer/v1/bridge`: no install data and no paths.
    pub async fn report(&self) -> PeerReply {
        let _ = timeout(self.0.options.report_wait, self.local(false)).await;
        let Some(result) = self.0.state.borrow().result.clone() else {
            return error_reply(503, "ASB is checking ASB Bridge.");
        };
        let own = (self.0.options.machine)();
        let start = [
            ("api", Lossless::Number(1.0)),
            ("asbVersion", text(&own.asb_version)),
            ("checkedAtMs", Lossless::Number(result.checked_at_ms as f64)),
        ];
        let Some(found) = &result.found else {
            let error =
                [("expectedVersion", text("")), ("apps", Lossless::Array(Vec::new())), ("error", text("check"))];
            return PeerReply { status: 200, body: object(start.into_iter().chain(error)) };
        };
        let version = found.expected_version.clone().map(|version| ("expectedVersion", version));
        let apps = found.apps.iter().filter(|app| MEMBER_PROVIDERS.contains(&&*app.provider));
        let apps = [("apps", Lossless::Array(apps.map(CoverageApp::report_json).collect()))];
        PeerReply { status: 200, body: object(start.into_iter().chain(version).chain(apps)) }
    }

    /// `POST /api/bridge/install`. The install runs to its end, also when the caller goes away. An error is one of `run_cli`.
    pub fn install(&self, body: &Lossless) -> LocalFuture<io::Result<PeerReply>> {
        let Some(choice) = install_choice(body) else {
            return Box::pin(async { Ok(error_reply(400, "Invalid install request.")) });
        };
        let source_id = match choice {
            Choice::All => None,
            Choice::Source(id) => Some(id.clone()),
        };
        {
            let mut state = self.0.state.borrow_mut();
            if state.is_installing {
                return Box::pin(async { Ok(error_reply(409, "An install is running. Wait for it to end.")) });
            }
            state.is_installing = true;
        }
        let installing = Installing(self.clone());
        run_to_end(async move { installing.0.run_install(source_id).await })
    }

    async fn run_install(&self, source_id: Option<Units>) -> io::Result<PeerReply> {
        let result = self.local(false).await;
        let is_chosen =
            |app: &&CoverageApp| app.can_install && source_id.as_ref().is_none_or(|id| app.source_id == *id);
        let chosen: Vec<_> = result.apps().iter().filter(is_chosen).map(|app| &app.install).collect();
        if chosen.is_empty() {
            return Ok(error_reply(404, "This profile has nothing to install."));
        }
        let run = |args: Vec<String>, env| {
            let args = ["install".to_owned()].into_iter().chain(args).collect();
            (self.0.options.run_cli)(CliCall { args, timeout: INSTALL_TIMEOUT, env })
        };
        let (own, plain): (Vec<_>, Vec<_>) =
            chosen.into_iter().partition(|install| install.claude_config_dir.is_some());
        let mut runs = Vec::new();
        let args = unique(plain.into_iter().map(|install| install.args.clone())).concat();
        if !args.is_empty() {
            runs.push(run(args, Vec::new()).await?);
        }
        for env in unique(own.into_iter().map(Install::env)) {
            runs.push(run(vec!["--claude".to_owned()], env).await?);
        }
        // A check that started during the runs can hold the old state, so the last check starts after them.
        let running = self.0.state.borrow().running.clone();
        if let Some(running) = running {
            running.wait().await;
        }
        self.local(true).await;
        let texts = runs.iter().flat_map(|run| [&*run.stdout, &*run.stderr]).filter(|text| !text.is_empty());
        let output = Units::from(&*texts.collect::<Vec<_>>().join("\n")).trim().slice(-MAX_OUTPUT, None);
        let is_ok = runs.iter().all(|run| run.code == Some(0));
        Ok(PeerReply { status: 200, body: object([("ok", Lossless::Bool(is_ok)), ("output", output.into())]) })
    }

    /// After a machine update: the same install as the Update button of the board, only for the apps that have an old ASB Bridge.
    pub async fn update_old(&self) -> io::Result<()> {
        let result = self.local(true).await;
        for app in result.apps().iter().filter(|app| app.state == "update" && app.can_install) {
            self.install(&object([("sourceId", app.source_id.clone().into())])).await?;
            // The reply of a running install is ready at once. Another install that waited for the same check can end now, as at the `await` of Node.js.
            tokio::task::yield_now().await;
        }
        Ok(())
    }
}

fn machine_json(member: &Lossless, value: &MemberValue, is_checking: bool) -> Lossless {
    let own = |name: &'static str| member.get(name).map(|field| (name, field.clone()));
    let entries = [
        own("machineId"),
        own("name"),
        Some(("isSelf", Lossless::Bool(false))),
        own("online"),
        own("lastOkAtMs"),
        own("asbVersion"),
        Some(("expectedVersion", value.expected_version.clone())),
        Some(("state", text(value.state))),
        Some(("checking", Lossless::Bool(is_checking))),
        Some(("checkedAtMs", value.checked_at_ms.clone())),
        Some(("apps", value.apps.clone())),
        Some(("live", value.live.clone())),
        value.error.clone().map(|error| ("error", error.into())),
    ];
    object(entries.into_iter().flatten())
}
