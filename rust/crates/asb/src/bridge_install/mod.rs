//! `asb bridge` (`scripts/asb-bridge.mjs`): installs, removes, and checks ASB Bridge in the agent apps.
//!
//! In 2.0.0 the entries of the apps start `asb` itself, not Bun: Codex starts the program inside its plugin folder, and agy, mcode, and Pi start the
//! private copy of `program_copy`. An entry of 1.26.0 still starts Bun, and `installed_copy_starts_bun` says so.

use std::fs::{self, Metadata};
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use asb_core::folder::is_file;
use asb_core::js::{self, Lossless};
use asb_core::path;
use asb_core::platform::{Env, Platform, env_text, home_dir};
use asb_core::platform_paths::find_executable;
use asb_core::process::{ErrorForm, Input, RunError, RunOptions, RunOutput, Runner, error_code, run_command};
use asb_core::program;
use asb_core::runtime_text::{SystemCall as _, uninterrupted};
use asb_core::safe_file::contents;
use regex::Regex;

mod agy;
mod claude;
mod codex;
mod main;
mod mcode;
mod migrate;
mod opencode;
mod pi;
mod program_copy;
mod registry;
mod skill;
mod status;

#[cfg(all(test, unix))]
#[path = "../../tests/bridge_fixture/mod.rs"]
mod bridge_fixture;

pub use agy::{AgyStatus, status_agy};
pub use codex::{CodexResult, codex_bun_on_path, has_old_plugin};
pub use main::{install, main, next_steps, run_bridge_process, uninstall};
pub use mcode::{McodeStatus, status_mcode};
pub use migrate::{MIGRATE_COMMAND, migrate};
pub use opencode::{OpencodeInstall, OpencodePaths, opencode_paths, parse_debug_paths};
pub use pi::{PiInstall, PiStatus, pi_doctor, status_pi};
pub use registry::{LinkResult, link_claude_registry};
pub use skill::{SkillState, skill_state};
pub use status::{
    ClaudeHomeStatus, ClaudeStatus, CodexStatus, OpencodeStatus, Status, Targets, detect_targets,
    installed_copy_starts_bun, status,
};

const PLUGIN_MANIFEST: &str = "bridge/.codex-plugin/plugin.json";
const CLAUDE_SKILL: &str = "bridge/agent-skills/claude/bridge";
const CODEX_SKILL: &str = "bridge/agent-skills/codex/bridge";
const OPENCODE_SKILL: &str = "bridge/agent-skills/opencode/bridge";
/// The program of the Codex plugin. 1.26.0 looked for `bridge/dist/server.js` here.
const PLUGIN_PROGRAM: &str = if cfg!(windows) { "bridge/bin/asb.exe" } else { "bridge/bin/asb" };

/// What the command line selects, and the parts of the system that a test replaces.
#[derive(Clone)]
pub struct BridgeOptions<'a> {
    /// `process.env`
    pub env: &'a Env,
    pub platform: Platform,
    /// The home folder of agy, mcode, Pi, and the search for Codex homes. `None`: the one of the environment.
    pub home: Option<&'a str>,
    /// `os.homedir()` of a test.
    pub os_home: Option<&'a str>,
    /// The ASB package. `None`: the one of this program.
    pub source_root: Option<&'a str>,
    /// The program that the private copy is made of. `None`: the one of the package.
    pub program: Option<&'a str>,
    pub proc_root: &'a str,
    pub claude_home: Option<String>,
    /// Only for `status`: more Claude homes to check.
    pub claude_homes: Vec<String>,
    pub codex_homes: Vec<String>,
    pub opencode: bool,
    pub opencode_config: Option<String>,
    pub agy: bool,
    pub pi: bool,
    pub mcode: bool,
    pub force: bool,
    pub run: Runner<'a>,
    pub print: &'a dyn Fn(&str),
    pub print_error: &'a dyn Fn(&str),
    /// For tests: gets the temporary file of `mcp.json`.
    pub before_rename: &'a dyn Fn(&Path) -> io::Result<()>,
}

impl<'a> BridgeOptions<'a> {
    pub fn new(env: &'a Env) -> Self {
        Self {
            env,
            platform: Platform::CURRENT,
            home: None,
            os_home: None,
            source_root: None,
            program: None,
            proc_root: "/proc",
            claude_home: None,
            claude_homes: Vec::new(),
            codex_homes: Vec::new(),
            opencode: false,
            opencode_config: None,
            agy: false,
            pi: false,
            mcode: false,
            force: false,
            run: &run_command,
            print: &program::log,
            print_error: &program::log_error,
            before_rename: &|_| Ok(()),
        }
    }

    fn os_home(&self) -> io::Result<String> {
        self.os_home.map_or_else(home_dir, |home| Ok(home.to_owned()))
    }

    /// `options.home || os.homedir()`
    fn home(&self) -> io::Result<String> {
        absolute(&self.given_home().map_or_else(|| self.os_home(), Ok)?)
    }

    fn given_home(&self) -> Option<String> {
        self.home.filter(|home| !home.is_empty()).map(str::to_owned)
    }

    fn default_claude_home(&self) -> io::Result<String> {
        match env_text(self.env, "CLAUDE_CONFIG_DIR") {
            "" => Ok(path::join(&[&self.os_home()?, ".claude"])),
            folder => Ok(folder.to_owned()),
        }
    }

    /// `absolute(options.claudeHome || defaultClaudeHome())`
    fn claude_home(&self) -> io::Result<String> {
        absolute(&self.claude_home.clone().map_or_else(|| self.default_claude_home(), Ok)?)
    }

    fn root(&self) -> io::Result<String> {
        match self.source_root {
            Some(root) => absolute(root),
            None => absolute(&program::package_root()?.to_string_lossy()),
        }
    }

    /// The package folder, when it has the files of ASB Bridge.
    fn checked_root(&self) -> io::Result<String> {
        let root = self.root()?;
        let files = [
            ".agents/plugins/marketplace.json",
            PLUGIN_PROGRAM,
            "bridge/dist/opencode.js",
            "bridge/agent-skills/opencode/bridge/SKILL.md",
        ];
        for file in files {
            runtime_file(&root, file)?;
        }
        Ok(root)
    }

    /// The program on PATH, for the system that ASB runs on.
    fn needed_program(&self, name: &str) -> io::Result<String> {
        find_executable(name, Platform::CURRENT, self.env)?
            .ok_or_else(|| io::Error::other(format!("ASB Bridge needs {name} on PATH.")))
    }
}

fn runtime_file(root: &str, file: &str) -> io::Result<Vec<u8>> {
    contents(&path::join(&[root, file]))?
        .ok_or_else(|| io::Error::other(format!("Missing ASB Bridge runtime file: {file}")))
}

fn absolute(value: &str) -> io::Result<String> {
    if !path::is_absolute(value) || value.contains(|char: char| char.is_ascii_control()) {
        return Err(io::Error::other("Bridge paths must be absolute and have no control characters."));
    }
    path::resolve_here(value)
}

/// `lstat`, or `None` for a missing file.
fn info(file: &str) -> io::Result<Option<Metadata>> {
    match uninterrupted(|| fs::symlink_metadata(file)).with_path("lstat", file) {
        Err(error) if error_code(&error) == "ENOENT" => Ok(None),
        info => info.map(Some),
    }
}

fn is_real_folder(file: &str) -> io::Result<bool> {
    Ok(info(file)?.is_some_and(|info| info.is_dir()))
}

/// The version of the package, as its manifest has it. `None` is the `undefined` of the baseline.
fn package_version(root: &str) -> io::Result<Option<Lossless>> {
    let bytes = contents(&path::join(&[root, PLUGIN_MANIFEST]))?;
    let text = bytes.map_or("null".into(), |bytes| String::from_utf8_lossy(&bytes).into_owned());
    match js::parse_lossless(&text).map_err(io::Error::other)? {
        Lossless::Null => Err(io::Error::other("Cannot read properties of null (reading 'version')")),
        manifest => Ok(manifest.get("version").cloned()),
    }
}

/// `${value}`
fn text_of(value: Option<&Lossless>) -> String {
    value.map_or_else(|| "undefined".to_owned(), |value| js::string_of(&value.to_value()).into_owned())
}

/// `left === right` for values of JSON: two objects are never the same one.
fn is_same(left: Option<&Lossless>, right: Option<&Lossless>) -> bool {
    left == right && !matches!(left, Some(Lossless::Array(_) | Lossless::Object(_)))
}

/// The JSON file of an installed part; `None` when it is missing, is `null`, or cannot be read.
fn read_json(file: &str) -> Option<Lossless> {
    let bytes = contents(file).ok()??;
    js::parse_lossless(&String::from_utf8_lossy(&bytes)).ok().filter(|value| *value != Lossless::Null)
}

/// Bun embeds the bridge package manifest in the bundle. Read it without running the installed code.
fn bundle_version(bytes: Option<&[u8]>) -> Option<Lossless> {
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\{name:"asb-bridge",version:"([0-9]+\.[0-9]+\.[0-9]+)""#).unwrap());
    Some(Lossless::String(VERSION.captures(&String::from_utf8_lossy(bytes?))?[1].into()))
}

/// The last part of a path of either system names Bun.
fn is_bun(command: &str) -> bool {
    let name = command.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
    name == "bun" || name == "bun.exe"
}

/// The entry of ASB in an MCP file of agy or mcode has exactly this argument.
fn is_own_server(server: &Lossless, bundle: &str) -> bool {
    matches!(server.get("args"), Some(Lossless::Array(args)) if args[..] == [Lossless::String(bundle.into())])
}

/// The `asb-bridge` entry in an MCP file of agy or mcode, and its command.
fn mcp_entry(config_file: &str) -> Option<(Lossless, String)> {
    let server = read_json(config_file)?.get("mcpServers")?.get("asb-bridge")?.clone();
    let Some(Lossless::String(command)) = server.get("command") else { return None };
    let command = command.to_string_lossy();
    Some((server, command))
}

/// As the entry of 1.26.0 does.
fn entry_starts_bun(config_file: &str) -> bool {
    mcp_entry(config_file).is_some_and(|(_, command)| is_bun(&command))
}

/// The program of the entry is there. Without an entry of ASB nothing is missing: an install needs no Bun.
fn entry_can_start(
    config_file: &str,
    bundle: &str,
    find_bun: impl FnOnce() -> io::Result<Option<String>>,
) -> io::Result<bool> {
    Ok(match mcp_entry(config_file) {
        Some((_, command)) if is_bun(&command) => find_bun()?.is_some(),
        Some((server, command)) if is_own_server(&server, bundle) => !path::is_absolute(&command) || is_file(&command),
        _ => true,
    })
}

/// How to start a program that PATH gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandLine {
    pub command: String,
    pub args: Vec<String>,
    pub windows_verbatim_arguments: bool,
}

/// Windows runs a .cmd or .bat file only through cmd.exe, which expands % and ! and splits at & | < > even in quotes.
pub fn command_line(file: &str, args: &[&str], platform: Platform) -> io::Result<CommandLine> {
    let name = file.to_ascii_lowercase();
    if !platform.is_windows() || !(name.ends_with(".cmd") || name.ends_with(".bat")) {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        return Ok(CommandLine { command: file.to_owned(), args, windows_verbatim_arguments: false });
    }
    let parts = || [file].into_iter().chain(args.iter().copied());
    if parts().any(|part| part.contains(['"', '%', '^', '&', '|', '<', '>', '!', '\r', '\n'])) {
        return Err(io::Error::other("This path cannot go to codex.cmd safely."));
    }
    // /s removes only the outer pair of quotes, so each part keeps its own quotes.
    let line = parts().map(|part| format!("\"{part}\"")).collect::<Vec<_>>().join(" ");
    let args = vec!["/d".into(), "/s".into(), "/c".into(), format!("\"{line}\"")];
    Ok(CommandLine { command: "cmd.exe".into(), args, windows_verbatim_arguments: true })
}

/// `execFileSync` with `stdio: ['ignore', 'pipe', 'pipe']`.
fn run_program(
    run: Runner,
    file: &str,
    args: &[&str],
    env: &Env,
    timeout_ms: u64,
) -> io::Result<Result<RunOutput, RunError>> {
    let line = command_line(file, args, Platform::CURRENT)?;
    let timeout = Some(std::time::Duration::from_millis(timeout_ms));
    let options = RunOptions {
        env: Some(env),
        input: Input::Empty,
        timeout,
        errors: ErrorForm::ExecFileSync,
        ..RunOptions::default()
    };
    if line.windows_verbatim_arguments {
        // `run_command` cannot give cmd.exe a finished line. std makes the same one for a .cmd file: cmd.exe, and each part in quotes.
        return Ok(run(file, args, &options));
    }
    let args: Vec<&str> = line.args.iter().map(String::as_str).collect();
    Ok(run(&line.command, &args, &options))
}

/// An object of the JSON output. A field with `None` is `undefined` in the baseline, and is not there.
fn object<const COUNT: usize>(fields: [(&str, Option<Lossless>); COUNT]) -> Lossless {
    let fields = fields.into_iter().filter_map(|(name, value)| Some((name.into(), value?)));
    Lossless::Object(fields.collect())
}

fn json(value: impl Into<serde_json::Value>) -> Option<Lossless> {
    Some(value.into().into())
}
