//! `asb bridge status`: reads only, and runs the version commands of the apps.

use std::io;
use std::sync::LazyLock;

use asb_core::folder::{FolderEntry, read_dir_entries};
use asb_core::js::{self, Lossless, Units};
use asb_core::path;
use asb_core::platform::{Platform, env_text};
use asb_core::platform_paths::find_executable;
use asb_core::process::{error_code, pid_error};
use asb_core::safe_file::remove_all;
use regex::Regex;
use serde_json::json;

use super::agy::{AgyStatus, status_agy};
use super::codex::{
    MARKETPLACE, OLD_WARNING, PLUGIN, cached_versions, codex_bun_on_path, detect_homes, has_old_plugin, is_enabled,
    plugin_starts_bun, read_config, sections, source_value,
};
use super::mcode::{McodeStatus, status_mcode};
use super::opencode::{OpencodePaths, opencode_paths};
use super::pi::{PiStatus, status_pi};
use super::skill::{SkillState, skill_current, skill_state};
use super::{
    BridgeOptions, CLAUDE_SKILL, CODEX_SKILL, OPENCODE_SKILL, absolute, entry_starts_bun, is_real_folder, is_same,
    json, object, package_version, read_json, run_program,
};
use crate::package::make_temporary_folder;

const REQUIREMENT: &str = "Cross-session messaging needs Claude Code 2.1.224 or later.";
const OLD_OPENCODE: &str = "OpenCode is older than 2.1.2; the ASB Bridge plugin will not load.";

/// The apps that ASB finds for this user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Targets {
    pub codex_homes: Vec<String>,
    pub claude_home: Option<String>,
    pub opencode_config: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CodexStatus {
    pub home: String,
    pub has_marketplace: bool,
    pub marketplace_source: Option<Units>,
    pub is_installed: bool,
    pub is_enabled: bool,
    pub versions: Vec<String>,
    pub expected_version: Option<Lossless>,
    pub version_matches: bool,
    pub trusts_session_start: bool,
    pub trusts_session_end: bool,
    pub skill: SkillState,
    pub skill_current: Option<bool>,
    pub old_plugin: bool,
    pub warning: Option<&'static str>,
    /// `None` also for a plugin that needs no Bun.
    pub bun_on_app_server_path: Option<bool>,
    pub state_files: usize,
}

impl CodexStatus {
    pub fn version(&self) -> Option<&str> {
        self.versions.last().map(String::as_str)
    }

    pub fn to_json(&self) -> Lossless {
        let plugin = object([
            ("installed", json(self.is_installed)),
            ("enabled", json(self.is_enabled)),
            ("versions", json(self.versions.clone())),
            ("version", json(self.version())),
            ("expectedVersion", self.expected_version.clone()),
            ("versionMatches", json(self.version_matches)),
        ]);
        let source = self.marketplace_source.clone().map_or(Lossless::Null, Lossless::String);
        object([
            ("home", json(&*self.home)),
            ("marketplace", Some(object([("installed", json(self.has_marketplace)), ("source", Some(source))]))),
            ("plugin", Some(plugin)),
            (
                "hooks",
                json(json!({ "session_start": self.trusts_session_start, "session_end": self.trusts_session_end })),
            ),
            ("skill", json(self.skill.as_str())),
            ("skillCurrent", json(self.skill_current)),
            ("oldPlugin", json(self.old_plugin)),
            ("warning", json(self.warning)),
            ("bunOnAppServerPath", json(self.bun_on_app_server_path)),
            ("stateFiles", json(self.state_files)),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeStatus {
    pub home: String,
    pub detected: bool,
    pub skill: SkillState,
    pub skill_current: Option<bool>,
    pub version: Option<String>,
    pub requirement: &'static str,
}

/// A home of `--claude-home`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeHomeStatus {
    pub home: String,
    pub detected: bool,
    pub skill: SkillState,
    pub skill_current: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpencodeStatus {
    pub config: String,
    pub detected: bool,
    pub plugin: SkillState,
    pub version: Lossless,
    pub expected_version: Option<Lossless>,
    pub version_matches: bool,
    pub skill: SkillState,
    pub skill_current: Option<bool>,
    pub claude_config_dir: String,
    pub state_dir: String,
    pub opencode_version: Option<String>,
    pub warning: Option<&'static str>,
    pub live_receivers: usize,
    pub live_receiver_sessions: Vec<Units>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub codex: Vec<CodexStatus>,
    pub claude: ClaudeStatus,
    pub claude_homes: Vec<ClaudeHomeStatus>,
    pub opencode: OpencodeStatus,
    pub agy: AgyStatus,
    pub pi: PiStatus,
    pub mcode: McodeStatus,
    pub live_receivers: usize,
    pub live_receiver_sessions: Vec<Units>,
    pub bun_version: Option<String>,
    pub codex_version: Option<String>,
    /// The whole answer of `opencode --version`.
    pub opencode_version: Option<String>,
}

impl Status {
    /// The value of `asb bridge status --json`. The engine reads it, also the one of 1.x.
    pub fn to_json(&self) -> Lossless {
        let claude = &self.claude;
        let claude_home = |item: &ClaudeHomeStatus| {
            json!({
                "home": item.home,
                "detected": item.detected,
                "skill": item.skill.as_str(),
                "skillCurrent": item.skill_current,
            })
        };
        let opencode = &self.opencode;
        object([
            ("codex", Some(Lossless::Array(self.codex.iter().map(CodexStatus::to_json).collect()))),
            (
                "claude",
                json(json!({
                    "home": claude.home,
                    "detected": claude.detected,
                    "skill": claude.skill.as_str(),
                    "skillCurrent": claude.skill_current,
                    "version": claude.version,
                    "requirement": claude.requirement,
                })),
            ),
            ("claudeHomes", json(self.claude_homes.iter().map(claude_home).collect::<Vec<_>>())),
            (
                "opencode",
                Some(object([
                    ("config", json(&*opencode.config)),
                    ("detected", json(opencode.detected)),
                    ("plugin", json(opencode.plugin.as_str())),
                    ("version", Some(opencode.version.clone())),
                    ("expectedVersion", opencode.expected_version.clone()),
                    ("versionMatches", json(opencode.version_matches)),
                    ("skill", json(opencode.skill.as_str())),
                    ("skillCurrent", json(opencode.skill_current)),
                    ("claudeConfigDir", json(&*opencode.claude_config_dir)),
                    ("stateDir", json(&*opencode.state_dir)),
                    ("opencodeVersion", json(opencode.opencode_version.clone())),
                    ("warning", json(opencode.warning)),
                    ("liveReceivers", json(opencode.live_receivers)),
                    ("liveReceiverSessions", text_list(&opencode.live_receiver_sessions)),
                ])),
            ),
            ("agy", Some(self.agy.to_json())),
            ("pi", Some(self.pi.to_json())),
            ("mcode", Some(self.mcode.to_json())),
            ("liveReceivers", json(self.live_receivers)),
            ("liveReceiverSessions", text_list(&self.live_receiver_sessions)),
            (
                "versions",
                json(
                    json!({ "bun": self.bun_version, "codex": self.codex_version, "opencode": self.opencode_version }),
                ),
            ),
        ])
    }
}

pub(super) fn text_list(texts: &[Units]) -> Option<Lossless> {
    Some(Lossless::Array(texts.iter().cloned().map(Lossless::String).collect()))
}

/// The entries of a folder, and none when it is missing.
pub(super) fn entries(directory: &str) -> io::Result<Vec<FolderEntry>> {
    match read_dir_entries(directory) {
        Err(error) if error_code(&error) == "ENOENT" => Ok(Vec::new()),
        entries => entries,
    }
}

/// The registry rows of a Claude home whose process runs.
#[derive(Clone, Debug, Default)]
pub struct LiveRows(Vec<Lossless>);

impl LiveRows {
    pub fn read(claude_home: &str) -> io::Result<Self> {
        let sessions = path::join(&[claude_home, "sessions"]);
        let is_live = |row: &Lossless| match row.get("pid") {
            Some(Lossless::Number(pid)) if pid.fract() == 0.0 && *pid > 0.0 && *pid <= f64::from(i32::MAX) => {
                pid_error(*pid as u32).is_none_or(|code| code == "EPERM")
            }
            _ => false,
        };
        let rows =
            entries(&sessions)?.into_iter().filter(|entry| entry.file_type.is_file() && entry.name.ends_with(".json"));
        // A stale or partial registry row is not a live receiver.
        Ok(Self(rows.filter_map(|entry| read_json(&path::join(&[&sessions, &entry.name]))).filter(is_live).collect()))
    }

    pub(super) fn of(&self, entrypoint: &str) -> Vec<&Lossless> {
        let entrypoint = Lossless::String(entrypoint.into());
        self.0.iter().filter(|row| row.get("entrypoint") == Some(&entrypoint)).collect()
    }
}

pub(super) fn session_ids(rows: &[&Lossless]) -> Vec<Units> {
    let id = |row: &&Lossless| match row.get("sessionId") {
        Some(Lossless::String(id)) => Some(id.clone()),
        _ => None,
    };
    rows.iter().filter_map(id).collect()
}

pub fn detect_targets(options: &BridgeOptions) -> io::Result<Targets> {
    let codex_homes = detect_homes(&options.home()?)?;
    let claude_home = options.claude_home()?;
    let opencode = opencode_paths(options)?;
    Ok(Targets {
        codex_homes,
        claude_home: is_real_folder(&claude_home)?.then_some(claude_home),
        opencode_config: is_real_folder(&opencode.config)?.then_some(opencode.config),
    })
}

/// `os.tmpdir()` of Node.js
fn temporary_root(options: &BridgeOptions) -> String {
    let first = |names: &[&str]| names.iter().map(|name| env_text(options.env, name)).find(|folder| !folder.is_empty());
    if cfg!(windows) {
        let system = || format!("{}\\temp", first(&["SystemRoot", "windir"]).unwrap_or("undefined"));
        let folder = first(&["TEMP", "TMP"]).map_or_else(system, str::to_owned);
        return match folder.strip_suffix('\\') {
            Some(rest) if !rest.is_empty() && !rest.ends_with(':') => rest.to_owned(),
            _ => folder,
        };
    }
    let folder = first(&["TMPDIR", "TMP", "TEMP"]).unwrap_or("/tmp");
    folder.strip_suffix('/').filter(|rest| !rest.is_empty()).unwrap_or(folder).to_owned()
}

/// The answer of `<name> --version`. Codex writes files into its home at each start, so it gets a new one.
fn tool_version(name: &str, options: &BridgeOptions) -> io::Result<Option<String>> {
    let Some(file) = find_executable(name, Platform::CURRENT, options.env)? else { return Ok(None) };
    let mut env = options.env.clone();
    let mut codex_home = None;
    if name == "codex" {
        let home = make_temporary_folder(&path::join(&[&temporary_root(options), "asb-bridge-version-"]))?;
        env.insert("CODEX_HOME".into(), home.clone());
        codex_home = Some(home);
    }
    let output = run_program(options.run, &file, &["--version"], &env, 0);
    codex_home.map_or(Ok(()), remove_all)?;
    Ok(output.ok().and_then(Result::ok).map(|output| js::trim(&output.stdout).to_owned()))
}

fn codex_status(
    home: String,
    options: &BridgeOptions,
    root: &str,
    expected_version: Option<&Lossless>,
) -> io::Result<CodexStatus> {
    let config = read_config(&home)?;
    let parsed = sections(&config);
    let old_plugin = has_old_plugin(&config);
    let versions = cached_versions(&home)?;
    let trusts =
        |event: &str| parsed.contains_key(&format!(r#"hooks.state."asb-bridge@asb:hooks/hooks.json:{event}:0:0""#));
    let skill = path::join(&[&home, "skills/bridge"]);
    let version = versions.last().map(|version| Lossless::String((&**version).into())).unwrap_or(Lossless::Null);
    let starts_bun = plugin_starts_bun(&home, &parsed, &versions);
    Ok(CodexStatus {
        has_marketplace: parsed.contains_key(MARKETPLACE),
        marketplace_source: source_value(parsed.get(MARKETPLACE)),
        is_installed: parsed.contains_key(PLUGIN),
        is_enabled: is_enabled(parsed.get(PLUGIN)),
        version_matches: is_same(Some(&version), expected_version),
        expected_version: expected_version.cloned(),
        trusts_session_start: trusts("session_start"),
        trusts_session_end: trusts("session_end"),
        skill: skill_state(&skill)?,
        skill_current: skill_current(&skill, &path::join(&[root, CODEX_SKILL])),
        old_plugin,
        warning: old_plugin.then_some(OLD_WARNING),
        bun_on_app_server_path: if starts_bun { codex_bun_on_path(&home, options)? } else { None },
        state_files: entries(&path::join(&[&home, "plugin-state/asb-bridge"]))?
            .iter()
            .filter(|entry| entry.file_type.is_file())
            .count(),
        versions,
        home,
    })
}

fn opencode_status(
    options: &BridgeOptions,
    root: &str,
    paths: &OpencodePaths,
    raw_version: Option<&str>,
    detected: bool,
    expected_version: Option<&Lossless>,
    rows: &LiveRows,
) -> io::Result<OpencodeStatus> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+\.[0-9]+\.[0-9]+").unwrap());
    let opencode_version = raw_version.and_then(|text| VERSION.find(text)).map(|version| version.as_str().to_owned());
    let installed = read_json(&path::join(&[&paths.plugin(), "package.json"]));
    let version = installed.as_ref().and_then(|package| package.get("version")).cloned().unwrap_or(Lossless::Null);
    let live = rows.of("opencode-asb-bridge");
    let is_old = opencode_version.as_deref().is_some_and(|version| is_older(version, [2.0, 1.0, 2.0]));
    Ok(OpencodeStatus {
        config: paths.config.clone(),
        detected,
        plugin: skill_state(&paths.plugin())?,
        version_matches: is_same(Some(&version), expected_version),
        version,
        expected_version: expected_version.cloned(),
        skill: skill_state(&paths.skill())?,
        skill_current: skill_current(&paths.skill(), &path::join(&[root, OPENCODE_SKILL])),
        claude_config_dir: options.claude_home()?,
        state_dir: paths.bridge_state(),
        warning: is_old.then_some(OLD_OPENCODE),
        opencode_version,
        live_receivers: live.len(),
        live_receiver_sessions: session_ids(&live),
    })
}

fn is_older(version: &str, wanted: [f64; 3]) -> bool {
    let parts = version.split('.').map(js::parse_number);
    parts.zip(wanted).find(|(part, wanted)| part != wanted).is_some_and(|(part, wanted)| part < wanted)
}

fn claude_home_status(home: String, root: &str) -> io::Result<ClaudeHomeStatus> {
    let skill = path::join(&[&home, "skills/bridge"]);
    Ok(ClaudeHomeStatus {
        detected: is_real_folder(&home)?,
        skill: skill_state(&skill)?,
        skill_current: skill_current(&skill, &path::join(&[root, CLAUDE_SKILL])),
        home,
    })
}

pub fn status(options: &BridgeOptions) -> io::Result<Status> {
    let targets = detect_targets(options)?;
    let root = options.root()?;
    let expected_version = package_version(&root)?;
    let expected_version = expected_version.as_ref();
    let codex = targets
        .codex_homes
        .into_iter()
        .map(|home| codex_status(home, options, &root, expected_version))
        .collect::<io::Result<_>>()?;
    let rows = LiveRows::read(&options.claude_home()?)?;
    let receivers = rows.of("codex-asb-bridge");
    let paths = opencode_paths(options)?;
    let opencode_version = tool_version("opencode", options)?;
    let mut homes = options.claude_homes.iter().map(|home| absolute(home)).collect::<io::Result<Vec<_>>>()?;
    let mut known = std::collections::HashSet::new();
    homes.retain(|home| known.insert(home.clone()));
    let claude_homes = homes.into_iter().map(|home| claude_home_status(home, &root)).collect::<io::Result<_>>()?;
    let ClaudeHomeStatus { home, skill, skill_current, .. } = claude_home_status(options.claude_home()?, &root)?;
    let claude = ClaudeStatus {
        home,
        detected: targets.claude_home.is_some(),
        skill,
        skill_current,
        version: tool_version("claude", options)?,
        requirement: REQUIREMENT,
    };
    let detected = targets.opencode_config.is_some();
    let raw = opencode_version.as_deref();
    Ok(Status {
        codex,
        claude,
        claude_homes,
        opencode: opencode_status(options, &root, &paths, raw, detected, expected_version, &rows)?,
        agy: status_agy(options, &root, expected_version, &rows)?,
        pi: status_pi(options, &root, &rows)?,
        mcode: status_mcode(options, &root, expected_version, &rows)?,
        live_receivers: receivers.len(),
        live_receiver_sessions: session_ids(&receivers),
        bun_version: tool_version("bun", options)?,
        codex_version: tool_version("codex", options)?,
        opencode_version,
    })
}

pub(super) fn home_starts_bun(home: &str) -> io::Result<bool> {
    Ok(plugin_starts_bun(home, &sections(&read_config(home)?), &cached_versions(home)?))
}

/// An entry of 1.x is still there, so an app of this user needs Bun until its next `asb bridge install`.
pub fn installed_copy_starts_bun(options: &BridgeOptions) -> io::Result<bool> {
    for home in detect_homes(&options.home()?)? {
        if home_starts_bun(&home)? {
            return Ok(true);
        }
    }
    let starts_bun = entry_starts_bun(&super::agy::config_file(options)?)
        || entry_starts_bun(&super::mcode::config_file(options)?)
        || status_pi(options, &options.root()?, &LiveRows::default())?.starts_bun;
    Ok(starts_bun)
}
