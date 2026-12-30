//! Antigravity CLI (agy): its own `agy mcp` command changes its MCP config, and ASB copies the bundle.

use std::io;
use std::sync::LazyLock;

use asb_core::agy::mailbox::{agy_mailbox_dir, private_agy_mailbox};
use asb_core::hook_install::INSTALLED;
use asb_core::hook_install::agy::{agy_hook_status, agy_hooks_file};
use asb_core::js::{self, Lossless, Units};
use asb_core::machine_update::sha256_hex;
use asb_core::path;
use asb_core::platform::{Env, Platform, env_text};
use asb_core::platform_paths::find_executable;
use asb_core::process::error_code;
use asb_core::safe_file::{contents, remove_all, safe_parents, write_new_file};
use regex::Regex;

use super::program_copy::ProgramCopy;
use super::skill::{SkillState, check_skill, copy_skill, skill_state};
use super::status::{LiveRows, session_ids};
use super::{
    BridgeOptions, absolute, bundle_version, entry_can_start, info, is_own_server, json, object, run_program,
    runtime_file,
};

const BUNDLE: &str = "bridge/dist/agy.js";

struct Paths {
    env: Env,
    home: String,
    directory: String,
    config: String,
    bundle: String,
}

/// The MCP config of agy. The user can have keys in it, so ASB shows only its names and its hash.
struct Config {
    bytes: Option<Vec<u8>>,
    keys: Vec<Units>,
    server: Option<Lossless>,
}

pub(super) struct Target {
    paths: Paths,
    agy: String,
    before: Config,
    copy: Option<ProgramCopy>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgyStatus {
    pub detected: bool,
    /// The program that the installed entry starts is there: the private copy of ASB, or Bun for an entry of 1.x. True without an entry of ASB.
    pub bun: bool,
    pub hook: &'static str,
    pub files: SkillState,
    pub list_ok: bool,
    pub registered: bool,
    pub enabled: bool,
    pub version_matches: bool,
    /// `null` also for a package with no version.
    pub expected_version: Lossless,
    pub version: Lossless,
    pub live_receivers: usize,
    pub live_receiver_sessions: Vec<Units>,
}

impl AgyStatus {
    pub fn to_json(&self) -> Lossless {
        object([
            ("detected", json(self.detected)),
            ("bun", json(self.bun)),
            ("hook", json(self.hook)),
            ("files", json(self.files.as_str())),
            ("listOk", json(self.list_ok)),
            ("registered", json(self.registered)),
            ("enabled", json(self.enabled)),
            ("versionMatches", json(self.version_matches)),
            ("expectedVersion", Some(self.expected_version.clone())),
            ("version", Some(self.version.clone())),
            ("liveReceivers", json(self.live_receivers)),
            ("liveReceiverSessions", super::status::text_list(&self.live_receiver_sessions)),
        ])
    }
}

fn agy_paths(options: &BridgeOptions) -> io::Result<Paths> {
    let variable = env_text(options.env, if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let own_home = || if path::is_absolute(variable) { Ok(variable.to_owned()) } else { options.os_home() };
    let home = absolute(&options.given_home().map_or_else(own_home, Ok)?)?;
    let mut env = options.env.clone();
    env.insert("HOME".into(), home.clone());
    let directory = path::join(&[&home, ".local/share/asb-bridge/agy"]);
    let config = path::join(&[&home, ".gemini/config/mcp_config.json"]);
    let bundle = path::join(&[&directory, "agy.js"]);
    Ok(Paths { env, home, directory, config, bundle })
}

/// The file that starts the private copy of ASB, when it is there.
pub(super) fn config_file(options: &BridgeOptions) -> io::Result<String> {
    Ok(agy_paths(options)?.config)
}

fn run_agy(agy: &str, env: &Env, args: &[&str], options: &BridgeOptions) -> io::Result<String> {
    let mut env = env.clone();
    env.insert("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "1".into());
    match run_program(options.run, agy, &[&["mcp"], args].concat(), &env, 5000) {
        Ok(Ok(output)) => Ok(output.stdout),
        _ => Err(io::Error::other(format!("agy mcp {} failed for ASB Bridge.", args[0]))),
    }
}

fn read_config(file: &str) -> io::Result<Config> {
    safe_parents(file)?;
    let bytes = contents(file)?;
    let text = String::from_utf8_lossy(bytes.as_deref().unwrap_or_default()).into_owned();
    if js::trim(&text).is_empty() {
        return Ok(Config { bytes, keys: Vec::new(), server: None });
    }
    let invalid = || io::Error::other("Invalid agy MCP config.");
    let config = js::parse_lossless(&text).map_err(|_| invalid())?;
    let (mut keys, server) = match config.get("mcpServers") {
        None | Some(Lossless::Null) => (Vec::new(), None),
        Some(Lossless::Object(servers)) => {
            (servers.keys().cloned().collect(), servers.get(&Units::from("asb-bridge")).cloned())
        }
        Some(_) => return Err(invalid()),
    };
    keys.sort_by(|a, b| a.as_slice().cmp(b.as_slice()));
    Ok(Config { bytes, keys, server: server.filter(|server| *server != Lossless::Null) })
}

fn show_config(stage: &str, config: &Config, print: &dyn Fn(&str)) {
    let keys = config.keys.iter().cloned().map(Lossless::String).collect();
    let keys = js::stringify_lossless(&Lossless::Array(keys));
    let hash = config.bytes.as_deref().map_or_else(|| "missing".to_owned(), sha256_hex);
    print(&format!("agy MCP {stage}: keys {keys}; sha256 {hash}"));
}

pub(super) fn check_agy(options: &BridgeOptions, is_install: bool) -> io::Result<Target> {
    if options.platform != Platform::Linux {
        return Err(io::Error::other("ASB Bridge for agy needs Linux."));
    }
    let paths = agy_paths(options)?;
    let agy = find_executable("agy", Platform::CURRENT, &paths.env)?
        .ok_or_else(|| io::Error::other("ASB Bridge needs agy on PATH."))?;
    if is_install && agy_hook_status(&agy_hooks_file(&paths.home), "", Platform::CURRENT) != INSTALLED {
        return Err(io::Error::other("Install the ASB agy hook first: asb agent agy-hook install."));
    }
    check_skill(&paths.directory, options.force)?;
    let before = read_config(&paths.config)?;
    let is_foreign = before
        .server
        .as_ref()
        .is_some_and(|server| js::truthy(&server.to_value()) && !is_own_server(server, &paths.bundle));
    if is_foreign && !options.force {
        return Err(io::Error::other("ASB will not change a foreign asb-bridge entry in agy."));
    }
    let copy = is_install.then(|| ProgramCopy::read(options)).transpose()?;
    Ok(Target { paths, agy, before, copy })
}

/// The folder that ASB made.
pub(super) fn install_agy(target: Target, root: &str, options: &BridgeOptions) -> io::Result<String> {
    let Target { paths, agy, before, copy } = target;
    let bytes = runtime_file(root, BUNDLE)?;
    show_config("before", &before, options.print);
    if let Some(old) = &before.bytes {
        match write_new_file(format!("{}.asb-backup", paths.config), old, 0o600) {
            Err(error) if error_code(&error) != "EEXIST" => return Err(error),
            _ => {}
        }
    }
    let copy = copy.expect("an install reads the program");
    copy.write_for(&paths.config, Some(&paths.bundle))?;
    copy_skill(&vec![("agy.js".into(), bytes)], &paths.directory, options.force)?;
    run_agy(&agy, &paths.env, &["add", "asb-bridge", &absolute(copy.file())?, &paths.bundle], options)?;
    show_config("after", &read_config(&paths.config)?, options.print);
    Ok(paths.directory)
}

pub(super) fn uninstall_agy(target: Target, options: &BridgeOptions) -> io::Result<String> {
    let Target { paths, agy, .. } = target;
    let mailbox = agy_mailbox_dir(&paths.env);
    if let Some(mailbox) = &mailbox
        && info(mailbox)?.is_some()
        && !private_agy_mailbox(mailbox)
    {
        return Err(io::Error::other("ASB will not remove a non-private agy mailbox."));
    }
    run_agy(&agy, &paths.env, &["remove", "asb-bridge"], options)?;
    remove_all(&paths.directory)?;
    mailbox.map_or(Ok(()), remove_all)?;
    Ok(paths.directory)
}

/// The state in `agy mcp list`: whether the line of ASB is on, and the program that it shows.
fn listed_entry(list: &str) -> Option<(bool, String)> {
    static LINE: LazyLock<Regex> = LazyLock::new(|| {
        const SPACE: &str = r"[\s\u{feff}--\u{85}]+";
        let line = r"[\n\r\u{2028}\u{2029}]";
        let rest = r"([^\n\r\u{2028}\u{2029}]+)";
        Regex::new(&format!("(?:^|{line})asb-bridge{SPACE}stdio{SPACE}(enabled|disabled){SPACE}{rest}")).unwrap()
    });
    let captures = LINE.captures(list)?;
    Some((&captures[1] == "enabled", js::trim(&captures[2]).to_owned()))
}

/// The list table can omit stdio arguments. Confirm the command there, and the exact bundle path in its config.
fn is_registered(paths: &Paths, shown: &str) -> io::Result<bool> {
    let Some(server) = read_config(&paths.config)?.server else { return Ok(false) };
    if !js::truthy(&server.to_value()) || !is_own_server(&server, &paths.bundle) {
        return Ok(false);
    }
    let command = server.get("command");
    if matches!(command, Some(Lossless::String(command)) if *command == Units::from(shown)) {
        return Ok(true);
    }
    let command = match command {
        None => "undefined".into(),
        Some(command) => js::try_string_of(&command.to_value())
            .map_err(|_| io::Error::other("Cannot convert object to primitive value"))?
            .into_owned(),
    };
    Ok(shown == format!("{command} {}", paths.bundle))
}

/// `rows` are the live registry rows of the Claude home.
pub fn status_agy(
    options: &BridgeOptions,
    root: &str,
    expected_version: Option<&Lossless>,
    rows: &LiveRows,
) -> io::Result<AgyStatus> {
    let paths = agy_paths(options)?;
    let agy = match options.platform {
        Platform::Linux => find_executable("agy", Platform::CURRENT, &paths.env)?,
        _ => None,
    };
    let has_bun = agy.is_some()
        && entry_can_start(&paths.config, &paths.bundle, || find_executable("bun", Platform::CURRENT, &paths.env))?;
    let files = if agy.is_some() { skill_state(&paths.directory)? } else { SkillState::Missing };
    let (mut registered, mut enabled, mut list_ok) = (false, false, false);
    if let Some(agy) = &agy
        && let Ok(list) = run_agy(agy, &paths.env, &["list"], options)
    {
        let state = listed_entry(&list).map_or(Ok((false, false)), |(is_enabled, shown)| {
            is_registered(&paths, &shown).map(|is_registered| (is_registered, is_registered && is_enabled))
        });
        list_ok = state.is_ok();
        (registered, enabled) = state.unwrap_or_default();
    }
    let shipped = if files == SkillState::Ok { contents(&path::join(&[root, BUNDLE]))? } else { None };
    let installed = if files == SkillState::Ok { contents(&paths.bundle).unwrap_or_default() } else { None };
    let version_matches = shipped.is_some() && installed == shipped;
    let expected_version = expected_version.cloned().unwrap_or(Lossless::Null);
    let package_version = bundle_version(shipped.as_deref()).unwrap_or(expected_version);
    let version = if version_matches {
        package_version.clone()
    } else {
        bundle_version(installed.as_deref()).unwrap_or(Lossless::Null)
    };
    let live = rows.of("agy-asb-bridge");
    let hook = match agy {
        Some(_) => agy_hook_status(&agy_hooks_file(&paths.home), "", Platform::CURRENT),
        None => "not installed",
    };
    Ok(AgyStatus {
        detected: agy.is_some(),
        bun: has_bun,
        hook,
        files,
        list_ok,
        registered,
        enabled,
        version_matches,
        expected_version: package_version,
        version,
        live_receivers: live.len(),
        live_receiver_sessions: session_ids(&live),
    })
}
