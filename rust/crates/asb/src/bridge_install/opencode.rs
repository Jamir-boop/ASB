//! OpenCode: the plugin folder with the JavaScript bundle, and the skill.

use std::io;
use std::sync::LazyLock;

use asb_core::js::{self, Lossless, Units};
use asb_core::path;
use asb_core::platform::env_text;
use asb_core::platform_paths::find_executable;
use asb_core::runtime_text::remove_file;
use asb_core::safe_file::{contents, remove_all, safe_parents};
use indexmap::IndexMap;
use regex::Regex;

use super::program_copy::ProgramCopy;
use super::skill::{Files, check_skill, copy_skill, replace_folder, skill_files, skill_state};
use super::status::entries;
use super::{
    BridgeOptions, OPENCODE_SKILL, absolute, json, object, package_version, read_json, run_program, runtime_file,
};

const SETTINGS: &str = "asb-bridge.json";

/// The folders of OpenCode for its settings and its state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpencodePaths {
    pub config: String,
    pub state: String,
}

impl OpencodePaths {
    pub(super) fn plugin(&self) -> String {
        path::join(&[&self.config, "plugins", "asb-bridge"])
    }

    pub(super) fn skill(&self) -> String {
        path::join(&[&self.config, "skills", "bridge"])
    }

    pub(super) fn bridge_state(&self) -> String {
        path::join(&[&self.state, "plugin-state", "asb-bridge"])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpencodeInstall {
    pub config: String,
    pub state: String,
    pub version: Option<Lossless>,
    pub claude_config_dir: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpencodeUninstall {
    pub config: String,
    pub history_kept: String,
}

/// The lines of `opencode debug paths` by their name in small letters.
pub fn parse_debug_paths(output: &str) -> IndexMap<String, String> {
    // OpenCode 2.1.4 pads the key to 10 characters and puts the value after a space, with no ':' or '='.
    static LINE: LazyLock<Regex> = LazyLock::new(|| {
        const SPACE: &str = r"[\s\u{feff}--\u{85}]";
        let value = r"([^\n\r\u{2028}\u{2029}]+?)";
        Regex::new(&format!("^{SPACE}*([a-zA-Z]+)(?:{SPACE}*[:=]{SPACE}*|{SPACE}+){value}{SPACE}*$")).unwrap()
    });
    // The pattern also takes the `\r` of a Windows line end.
    output
        .split('\n')
        .filter_map(|line| LINE.captures(line))
        .map(|captures| (captures[1].to_ascii_lowercase(), captures[2].to_owned()))
        .collect()
}

/// OpenCode paths: --opencode-config, else `opencode debug paths`, else XDG, else ~/.config/opencode.
pub fn opencode_paths(options: &BridgeOptions) -> io::Result<OpencodePaths> {
    let home = options.os_home()?;
    let fallback = |name: &str, folder: &[&str]| match env_text(options.env, name) {
        "" => path::join(&[&[home.as_str()], folder, &["opencode"]].concat()),
        base => path::join(&[base, "opencode"]),
    };
    let mut config =
        options.opencode_config.as_deref().filter(|config| !config.is_empty()).map(absolute).transpose()?;
    let mut state = None;
    if config.is_none()
        && let Some(file) = find_executable("opencode", options.platform, options.env)?
        && let Ok(Ok(output)) = run_program(options.run, &file, &["debug", "paths"], options.env, 5000)
    {
        let paths = parse_debug_paths(&output.stdout);
        // A bad folder ends the reading: the defaults follow.
        let read = |name| paths.get(name).map(|folder| absolute(folder)).transpose();
        if let Ok(folder) = read("config") {
            config = folder;
            state = read("state").unwrap_or_default();
        }
    }
    let or_default = |found: Option<String>, name, folder| found.map_or_else(|| absolute(&fallback(name, folder)), Ok);
    Ok(OpencodePaths {
        config: or_default(config, "XDG_CONFIG_HOME", &[".config"])?,
        state: or_default(state, "XDG_STATE_HOME", &[".local", "state"])?,
    })
}

pub(super) fn check_install(paths: &OpencodePaths, force: bool) -> io::Result<()> {
    for file in ["plugins/asb-bridge/.asb-bridge.json", "skills/bridge/.asb-bridge.json", "plugins/asb-bridge/index.js"]
    {
        safe_parents(&path::join(&[&paths.config, file]))?;
    }
    for (directory, name) in [(paths.plugin(), "OpenCode plugin"), (paths.skill(), "bridge skill")] {
        let state = skill_state(&directory)?;
        if !force && !state.is_free() {
            return Err(io::Error::other(format!(
                "ASB will not change a {} {name}: {directory}. Use --force to replace it.",
                state.as_str()
            )));
        }
    }
    Ok(())
}

pub(super) fn install_opencode(
    options: &BridgeOptions,
    paths: OpencodePaths,
    copy: &ProgramCopy,
) -> io::Result<OpencodeInstall> {
    let root = options.checked_root()?;
    check_install(&paths, options.force)?;
    let version = package_version(&root)?;
    let bundle = runtime_file(&root, "bridge/dist/opencode.js")?;
    let claude_config_dir = options.claude_home()?;
    let package = object([
        ("name", json("asb-bridge")),
        ("version", version.clone()),
        ("type", json("module")),
        ("exports", json(serde_json::json!({ ".": "./index.js" }))),
    ]);
    let settings = object([
        ("schema", json(1)),
        ("claudeConfigDir", json(&*claude_config_dir)),
        ("stateDir", json(paths.bridge_state())),
        // The plugin starts it for each session.
        ("program", json(copy.file())),
    ]);
    let files: Files = vec![
        ("index.js".into(), bundle),
        ("package.json".into(), pretty_file(&package)),
        (SETTINGS.into(), pretty_file(&settings)),
    ];
    copy.write_for(&path::join(&[&paths.plugin(), SETTINGS]), None)?;
    replace_folder(&paths.plugin(), &files, 0o666)?;
    copy_skill(&skill_files(&path::join(&[&root, OPENCODE_SKILL]))?, &paths.skill(), options.force)?;
    Ok(OpencodeInstall { config: paths.config, state: paths.state, version, claude_config_dir })
}

pub(super) fn pretty_file(value: &Lossless) -> Vec<u8> {
    format!("{}\n", js::stringify_pretty_lossless(value)).into_bytes()
}

pub(super) fn check_uninstall(paths: &OpencodePaths, force: bool) -> io::Result<()> {
    check_skill(&paths.plugin(), force)?;
    check_skill(&paths.skill(), force)
}

pub(super) fn uninstall_opencode(options: &BridgeOptions, paths: OpencodePaths) -> io::Result<OpencodeUninstall> {
    options.checked_root()?;
    check_uninstall(&paths, options.force)?;
    let mut claude_config_dir = options.claude_home()?;
    // No good record: the Claude home of the command line counts.
    if let Some(Lossless::String(folder)) =
        read_json(&path::join(&[&paths.plugin(), SETTINGS])).as_ref().and_then(|file| file.get("claudeConfigDir"))
        && let Ok(folder) = absolute(&folder.to_string_lossy())
    {
        claude_config_dir = folder;
    }
    remove_all(paths.plugin())?;
    remove_all(paths.skill())?;
    withdraw_rows(&claude_config_dir)?;
    let history_kept = paths.bridge_state();
    Ok(OpencodeUninstall { config: paths.config, history_kept })
}

/// Uninstall must withdraw live OpenCode registry rows. The running server keeps the loaded plugin in memory.
fn withdraw_rows(claude_config_dir: &str) -> io::Result<()> {
    let sessions = path::join(&[claude_config_dir, "sessions"]);
    for entry in entries(&sessions)? {
        if entry.file_type.is_file() && entry.name.ends_with(".json") {
            // A stale or partial registry row is not a live receiver.
            let _ = withdraw_row(&sessions, &path::join(&[&sessions, &entry.name]));
        }
    }
    Ok(())
}

fn withdraw_row(sessions: &str, file: &str) -> io::Result<()> {
    let Some(bytes) = contents(file)? else { return Ok(()) };
    let row = js::parse_lossless(&String::from_utf8_lossy(&bytes)).map_err(io::Error::other)?;
    if row.get("entrypoint") != Some(&Lossless::String(Units::from("opencode-asb-bridge"))) {
        return Ok(());
    }
    let Some(Lossless::Number(pid)) = row.get("pid") else { return Ok(()) };
    if pid.fract() != 0.0 || *pid <= 0.0 {
        return Ok(());
    }
    remove_file(file)?;
    let start = format!("{}.", js::number_text(*pid));
    for other in entries(sessions)? {
        if other.file_type.is_file() && other.name.starts_with(&start) && other.name.ends_with(".key") {
            remove_file(path::join(&[sessions, &other.name]))?;
        }
    }
    Ok(())
}
