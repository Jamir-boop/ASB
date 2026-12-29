//! MiniMax Code: only <data>/mcp.json and the copied Bridge bundle (on Windows in %LOCALAPPDATA%\asb, so the profile gets no `.local`).

use std::io;

use asb_core::agy::mailbox::private_agy_mailbox;
use asb_core::hook_install::mcode::{
    McpEntry, McpState, change_mcode_mcp, mcode_hook_status, mcode_hooks_file, mcode_mcp_file, mcode_mcp_status,
};
use asb_core::hook_install::{HookAction, INSTALLED, NOT_INSTALLED, REMOVED, UNCHANGED};
use asb_core::js::{Lossless, Units};
use asb_core::mcode::live::mcode_data_dir;
use asb_core::mcode::mailbox::mcode_mailbox_dir;
use asb_core::path;
use asb_core::platform::{Env, Platform, env_text};
use asb_core::platform_paths::{executable_file, find_bun, find_executable};
use asb_core::safe_file::{contents, remove_all};

use super::program_copy::ProgramCopy;
use super::skill::{Files, SkillState, check_skill, copy_skill, skill_state};
use super::status::{LiveRows, session_ids, text_list};
use super::{BridgeOptions, absolute, bundle_version, entry_can_start, info, json, object, runtime_file};

const BUNDLE: &str = "bridge/dist/mcode.js";
const CONSOLE_HELPER: &str = "scripts/asb-console-input.ps1";

struct Paths {
    env: Env,
    data_dir: String,
    directory: String,
    bundle: String,
}

pub(super) struct Target {
    paths: Paths,
    copy: Option<ProgramCopy>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct McodeStatus {
    pub detected: bool,
    /// The program that the installed entry starts is there: the private copy of ASB, or Bun for an entry of 1.x. True without an entry of ASB.
    pub bun: bool,
    pub hook: &'static str,
    pub files: SkillState,
    pub registered: bool,
    pub foreign: bool,
    /// `null` also for a package with no version.
    pub expected_version: Lossless,
    pub version_matches: bool,
    pub live_receivers: usize,
    pub live_receiver_sessions: Vec<Units>,
}

impl McodeStatus {
    pub fn to_json(&self) -> Lossless {
        object([
            ("detected", json(self.detected)),
            ("bun", json(self.bun)),
            ("hook", json(self.hook)),
            ("files", json(self.files.as_str())),
            ("registered", json(self.registered)),
            ("foreign", json(self.foreign)),
            ("expectedVersion", Some(self.expected_version.clone())),
            ("versionMatches", json(self.version_matches)),
            ("liveReceivers", json(self.live_receivers)),
            ("liveReceiverSessions", text_list(&self.live_receiver_sessions)),
        ])
    }
}

fn mcode_paths(options: &BridgeOptions) -> io::Result<Paths> {
    let is_windows = options.platform.is_windows();
    let user_profile = env_text(options.env, "USERPROFILE");
    let home = match options.given_home() {
        Some(home) => home,
        None if is_windows && !user_profile.is_empty() => user_profile.to_owned(),
        None => options.os_home()?,
    };
    let home = absolute(&home)?;
    let data_dir = mcode_data_dir(options.env, &home)?;
    let directory = if is_windows {
        path::join(&[&super::program_copy::local_app_data(options.env, &home), "asb", "asb-bridge", "mcode"])
    } else {
        path::join(&[&home, ".local/share/asb-bridge/mcode"])
    };
    let mut env = options.env.clone();
    env.insert("HOME".into(), home);
    let bundle = path::join(&[&directory, "mcode.js"]);
    Ok(Paths { env, data_dir, directory, bundle })
}

pub(super) fn config_file(options: &BridgeOptions) -> io::Result<String> {
    Ok(mcode_mcp_file(&mcode_paths(options)?.data_dir))
}

pub(super) fn check_mcode(options: &BridgeOptions, is_install: bool) -> io::Result<Target> {
    if options.platform == Platform::MacOs {
        return Err(io::Error::other("ASB Bridge for mcode needs Linux or Windows."));
    }
    let paths = mcode_paths(options)?;
    if is_install && mcode_hook_status(&mcode_hooks_file(&paths.data_dir), "", options.platform) != INSTALLED {
        return Err(io::Error::other("Install the ASB mcode hook first: asb agent mcode-hook install."));
    }
    check_skill(&paths.directory, options.force)?;
    match mcode_mcp_status(&mcode_mcp_file(&paths.data_dir), &paths.bundle, "") {
        McpState::Invalid => return Err(io::Error::other("Invalid mcode MCP config.")),
        McpState::Foreign if !options.force => {
            return Err(io::Error::other("ASB will not change a foreign asb-bridge entry in mcode."));
        }
        _ => {}
    }
    let copy = is_install.then(|| ProgramCopy::read(options)).transpose()?;
    Ok(Target { paths, copy })
}

/// The folder that ASB made.
pub(super) fn install_mcode(target: Target, root: &str, options: &BridgeOptions) -> io::Result<String> {
    let Target { paths, copy } = target;
    let mut files: Files = vec![("mcode.js".into(), runtime_file(root, BUNDLE)?)];
    if options.platform.is_windows() {
        // On Windows the Bridge types a message with the console helper, next to its bundle.
        let helper = contents(&path::join(&[root, CONSOLE_HELPER]))?
            .ok_or_else(|| io::Error::other(format!("Missing ASB runtime file: {CONSOLE_HELPER}")))?;
        files.push(("asb-console-input.ps1".into(), helper));
    }
    let copy = copy.expect("an install reads the program");
    copy.write_for(&mcode_mcp_file(&paths.data_dir), None)?;
    copy_skill(&files, &paths.directory, options.force)?;
    let entry = McpEntry { bundle: &paths.bundle, command: copy.file(), is_forced: false };
    match change_mcode_mcp(HookAction::Install, &paths.data_dir, entry, options.before_rename) {
        INSTALLED | UNCHANGED => Ok(paths.directory),
        result => Err(io::Error::other(format!("mcode MCP install failed: {result}."))),
    }
}

pub(super) fn uninstall_mcode(target: Target, options: &BridgeOptions) -> io::Result<String> {
    let paths = target.paths;
    let mailbox = if options.platform.is_windows() { None } else { mcode_mailbox_dir(&paths.env) };
    if let Some(mailbox) = &mailbox
        && info(mailbox)?.is_some()
        && !private_agy_mailbox(mailbox)
    {
        return Err(io::Error::other("ASB will not remove a non-private mcode mailbox."));
    }
    let entry = McpEntry { bundle: &paths.bundle, command: "", is_forced: false };
    match change_mcode_mcp(HookAction::Remove, &paths.data_dir, entry, options.before_rename) {
        REMOVED | NOT_INSTALLED => {}
        result => return Err(io::Error::other(format!("mcode MCP removal failed: {result}."))),
    }
    remove_all(&paths.directory)?;
    mailbox.map_or(Ok(()), remove_all)?;
    Ok(paths.directory)
}

/// `rows` are the live registry rows of the Claude home.
pub fn status_mcode(
    options: &BridgeOptions,
    root: &str,
    expected_version: Option<&Lossless>,
    rows: &LiveRows,
) -> io::Result<McodeStatus> {
    let paths = mcode_paths(options)?;
    let files = skill_state(&paths.directory)?;
    let shipped = if files == SkillState::Ok { contents(&path::join(&[root, BUNDLE]))? } else { None };
    let installed = if files == SkillState::Ok { contents(&paths.bundle).unwrap_or_default() } else { None };
    let mcp_file = mcode_mcp_file(&paths.data_dir);
    let current = mcode_mcp_status(&mcp_file, &paths.bundle, "");
    let live = rows.of("mcode-asb-bridge");
    // mcode starts an MCP server without a shell, so Windows needs bun.exe, not the npm shim bun.cmd.
    let find_bun = || match options.platform {
        Platform::Windows => find_bun(options.platform, &paths.env, executable_file),
        platform => find_executable("bun", platform, &paths.env),
    };
    Ok(McodeStatus {
        detected: find_executable("mcode", options.platform, &paths.env)?.is_some(),
        bun: entry_can_start(&mcp_file, &paths.bundle, find_bun)?,
        hook: mcode_hook_status(&mcode_hooks_file(&paths.data_dir), "", options.platform),
        files,
        registered: current == McpState::Own { installed: true },
        foreign: current == McpState::Foreign,
        expected_version: bundle_version(shipped.as_deref())
            .or_else(|| expected_version.cloned())
            .unwrap_or(Lossless::Null),
        version_matches: shipped.is_some() && installed == shipped,
        live_receivers: live.len(),
        live_receiver_sessions: session_ids(&live),
    })
}
