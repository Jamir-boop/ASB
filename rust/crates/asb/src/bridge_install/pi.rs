//! Pi: only <Pi agent folder>/extensions/asb-bridge. ASB changes no other file in the Pi agent folder.

use std::io;

use asb_core::folder::is_file;
use asb_core::hook_install::agy::DoctorRow;
use asb_core::js::{Lossless, Units};
use asb_core::path;
use asb_core::pi::pi_agent_dir;
use asb_core::platform::env_text;
use asb_core::platform_paths::{executable_file, find_bun, find_executable, pi_bridge_state_dir};
use asb_core::safe_file::{contents, remove_all};

use super::opencode::pretty_file;
use super::program_copy::ProgramCopy;
use super::skill::{Files, SkillState, check_skill, has_files, replace_folder, skill_state};
use super::status::{LiveRows, session_ids, text_list};
use super::{BridgeOptions, absolute, is_bun, json, object, package_version, read_json};

/// Each file of the package with its name in the extension.
const BUNDLES: [(&str, &str); 2] = [("bridge/dist/pi.js", "index.js"), ("bridge/dist/pi-host.js", "host.js")];
const SETTINGS: &str = "asb-bridge.json";

pub(super) struct Target {
    home: String,
    directory: String,
    copy: Option<ProgramCopy>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiInstall {
    pub directory: String,
    pub is_changed: bool,
    pub version: Option<Lossless>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiExtension {
    Missing,
    /// Changed, or not from ASB.
    Modified,
    /// Another ASB Bridge build.
    Old,
    Current,
}

impl PiExtension {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Modified => "modified",
            Self::Old => "old",
            Self::Current => "current",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiStatus {
    pub detected: bool,
    /// The program that the extension starts is there: the private copy of ASB, or Bun for an extension of 1.x and without one.
    pub bun: bool,
    pub directory: String,
    pub extension: PiExtension,
    pub version: Lossless,
    pub live_receivers: usize,
    pub live_receiver_sessions: Vec<Units>,
    /// The extension starts Bun, as each one of 1.x does. Not in the JSON.
    pub starts_bun: bool,
}

impl PiStatus {
    pub fn to_json(&self) -> Lossless {
        object([
            ("detected", json(self.detected)),
            ("bun", json(self.bun)),
            ("directory", json(&*self.directory)),
            ("extension", json(self.extension.as_str())),
            ("version", Some(self.version.clone())),
            ("liveReceivers", json(self.live_receivers)),
            ("liveReceiverSessions", text_list(&self.live_receiver_sessions)),
        ])
    }
}

fn pi_target(options: &BridgeOptions) -> io::Result<Target> {
    let own_home = || match env_text(options.env, if options.platform.is_windows() { "USERPROFILE" } else { "HOME" }) {
        "" => options.os_home(),
        home => Ok(home.to_owned()),
    };
    let home = absolute(&options.given_home().map_or_else(own_home, Ok)?)?;
    let agent_dir = absolute(&pi_agent_dir(options.env, &home)?)?;
    let directory = path::join(&[&agent_dir, "extensions", "asb-bridge"]);
    Ok(Target { home, directory, copy: None })
}

/// The file that starts the private copy of ASB, when it is there.
pub(super) fn config_file(options: &BridgeOptions) -> io::Result<String> {
    Ok(path::join(&[&pi_target(options)?.directory, SETTINGS]))
}

pub(super) fn check_pi(options: &BridgeOptions, is_install: bool) -> io::Result<Target> {
    let mut target = pi_target(options)?;
    check_skill(&target.directory, options.force)?;
    target.copy = is_install.then(|| ProgramCopy::read(options)).transpose()?;
    Ok(target)
}

pub(super) fn install_pi(target: Target, root: &str, options: &BridgeOptions) -> io::Result<PiInstall> {
    let mut files = Files::new();
    for (shipped, name) in BUNDLES {
        if let Some(bytes) = contents(&path::join(&[root, shipped]))? {
            files.push((name.into(), bytes));
        }
    }
    if files.len() < BUNDLES.len() {
        return Err(io::Error::other("Missing ASB Bridge runtime file: bridge/dist/pi.js or bridge/dist/pi-host.js"));
    }
    let version = package_version(root)?;
    let claude_config_dir = match env_text(options.env, "CLAUDE_CONFIG_DIR") {
        "" => absolute(&path::join(&[&target.home, ".claude"]))?,
        folder => absolute(folder)?,
    };
    let copy = target.copy.expect("an install reads the program");
    let package = object([("name", json("asb-bridge")), ("version", version.clone()), ("type", json("module"))]);
    // Pi can start from a desktop launcher with another PATH, so the extension keeps the whole path of the program that it starts. The key has the
    // name of 1.x, which put Bun there.
    let settings = object([
        ("schema", json(1)),
        ("claudeConfigDir", json(claude_config_dir)),
        ("stateDir", json(pi_bridge_state_dir(options.env, &target.home, options.platform))),
        ("bun", json(copy.file())),
    ]);
    files.push(("package.json".into(), pretty_file(&package)));
    files.push((SETTINGS.into(), pretty_file(&settings)));
    copy.write_for(&path::join(&[&target.directory, SETTINGS]), None)?;
    let is_changed = !(skill_state(&target.directory).is_ok_and(|state| state == SkillState::Ok)
        && has_files(&target.directory, &files));
    if is_changed {
        replace_folder(&target.directory, &files, 0o600)?;
    }
    Ok(PiInstall { directory: target.directory, is_changed, version })
}

/// The folder that is gone.
pub(super) fn uninstall_pi(target: Target) -> io::Result<String> {
    remove_all(&target.directory)?;
    Ok(target.directory)
}

/// `rows` are the live registry rows of the Claude home.
pub fn status_pi(options: &BridgeOptions, root: &str, rows: &LiveRows) -> io::Result<PiStatus> {
    let Target { directory, .. } = pi_target(options)?;
    let files = skill_state(&directory)?;
    let mut is_current = files == SkillState::Ok;
    if is_current {
        for (shipped, installed) in BUNDLES {
            let bytes = contents(&path::join(&[root, shipped]))?;
            is_current &= bytes.is_some() && contents(&path::join(&[&directory, installed]))? == bytes;
        }
    }
    let field =
        |file: &str, name: &str| read_json(&path::join(&[&directory, file])).and_then(|file| file.get(name).cloned());
    let saved = match field(SETTINGS, "bun") {
        Some(Lossless::String(program)) => program.to_string_lossy(),
        _ => String::new(),
    };
    let has_saved = path::is_absolute(&saved) && is_file(&saved);
    let starts_bun = files != SkillState::Missing && (!path::is_absolute(&saved) || is_bun(&saved));
    // The extension starts the program that the install saved first, so that Bun counts even when PATH has none.
    let bun = if starts_bun || files == SkillState::Missing {
        find_bun(options.platform, options.env, executable_file)?.is_some() || has_saved
    } else {
        has_saved
    };
    let live = rows.of("pi-asb-bridge");
    Ok(PiStatus {
        detected: find_executable("pi", options.platform, options.env)?.is_some(),
        bun,
        extension: match files {
            SkillState::Missing => PiExtension::Missing,
            SkillState::Ok if is_current => PiExtension::Current,
            SkillState::Ok => PiExtension::Old,
            _ => PiExtension::Modified,
        },
        version: field("package.json", "version").unwrap_or(Lossless::Null),
        directory,
        live_receivers: live.len(),
        live_receiver_sessions: session_ids(&live),
        starts_bun,
    })
}

/// asb doctor: one line of the group `Options` with the extension state, only when pi is on PATH or the extension folder exists.
pub fn pi_doctor(options: &BridgeOptions) -> io::Result<Option<DoctorRow>> {
    let pi = status_pi(options, &options.root()?, &LiveRows::default())?;
    if !pi.detected && pi.extension == PiExtension::Missing {
        return Ok(None);
    }
    // Without its program the extension keeps only the live state: no receiver, so no messages.
    let level = match pi.extension {
        PiExtension::Current if pi.bun => "ok",
        PiExtension::Missing => "info",
        _ => "warn",
    };
    let mut text = format!("Pi extension: {}", pi.extension.as_str());
    if pi.starts_bun {
        text += &format!("; Bun: {}", if pi.bun { "found" } else { "not found" });
    } else if pi.extension != PiExtension::Missing && !pi.bun {
        text += "; ASB helper: not found";
    }
    Ok(Some(DoctorRow { id: "pi", level, text }))
}
